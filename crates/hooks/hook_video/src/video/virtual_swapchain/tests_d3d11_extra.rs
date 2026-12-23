use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11Texture2D, IDXGIFactory1,
};

use super::sample_desc;
use super::*;
use crate::video::com::{
    self, DxgiFactory4Ext, ID3D12Device, IDXGIFactory4, IID_ID3D12DEVICE, IID_IDXGIFACTORY1,
};
use crate::video::virtual_swapchain::com::test_com::{
    D3d11Device1TestExt, D3d11Device5TestExt, ID3D11Device1, IDXGISwapChain4, IID_ID3D11TEXTURE2D,
    SwapChain4TestExt,
};

#[test]
fn d3d11_bitblt_sequential_preserves_buffer_zero_across_present() {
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
    // SAFETY: `factory`, `dev`, and `desc` are valid live test objects.
    let (swap_raw, _, _) =
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &desc, true) }
            .expect("D3D11 BitBlt SEQUENTIAL virtual swapchain created on WARP");
    // SAFETY: `try_create_swap_chain` returned an owned `IDXGISwapChain4` pointer.
    let swap = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_raw) }.unwrap();

    // Frame 0: call GetBuffer(0), clear to blue, Present -> must copy out to slot 1 (preserving slot 0).
    let buf0 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let rtv0 = dev.create_render_target_view(&buf0).unwrap();
    ctx.clear_render_target_view(&rtv0, &[0.0f32, 0.0, 1.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    let pub0 = capture::published().expect("sequential frame 0 published");
    assert_eq!(
        pub0.slot, 1,
        "SEQUENTIAL copies out to alternate ring slot instead of publishing slot 0"
    );

    // Frame 1: GetBuffer(0) again MUST return the same texture with blue intact, and Present copies to slot 2.
    let buf1 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    assert_eq!(
        buf1.as_raw(),
        buf0.as_raw(),
        "SEQUENTIAL keeps buffer 0 pinned to the same retained texture"
    );
    assert_eq!(swap.present(0, 0), S_OK);
    let pub1 = capture::published().expect("sequential frame 1 published");
    assert_eq!(
        pub1.slot, 2,
        "SEQUENTIAL ping-pongs copy-out across alternate slots"
    );

    // Verify slot 2 received the preserved blue pixels from buffer 0.
    let (h_tex2, h_fence) = {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[2], ring.handles[SLOTS])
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
    let opened_tex2 = dev1
        .open_shared_resource1::<ID3D11Texture2D>(h_tex2, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let opened_fence = dev5.open_shared_fence(h_fence).unwrap();
    let start = Instant::now();
    while opened_fence.completed_value() < pub1.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    let px2 = d3d11::read_pixels(d2.as_raw(), d2_ctx.as_raw(), opened_tex2.as_raw(), w, h);
    assert_eq!(
        px2[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x0000ff,
        "retained blue pixel copied out on frame 1"
    );

    capture::configure(false, None, None);
}

#[test]
fn event_driven_slot_wait_wakes_on_fence_signal_and_handles_reading_only() {
    use peerparty_protocol::frame_ring::{BLOCK_SIZE, FLAG_COMPOSITOR_LIVE, NONE, RingHeader};
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
    };

    let _turn = capture::tests::scoped_capture_test();
    let (map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    // SAFETY: `map` is a valid file-mapping handle of size `BLOCK_SIZE`.
    let view =
        unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, BLOCK_SIZE) }.Value as *mut u8;
    assert!(!view.is_null());
    // SAFETY: `view` points to a freshly mapped `BLOCK_SIZE` region owned by this test.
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
    let dev5 = dev.query::<ID3D11Device5>().unwrap();
    let ctx4 = ctx.query::<ID3D11DeviceContext4>().unwrap();

    let fence = dev5.create_fence(0, D3D11_FENCE_FLAG_SHARED).unwrap();
    // SAFETY: Null parameters create an unnamed auto-reset event.
    let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!slot_event.is_null());

    let ring_gen = 42u32;

    // Case 1: slot 1 blocked by unreleased GPU fence 5; background signal wakes immediately.
    hdr.released_gen[1].store(ring_gen, Ordering::SeqCst);
    hdr.released[1].store(5, Ordering::SeqCst);
    let ctx4_raw = ctx4.as_raw();
    let ctx_raw_bg = ctx.as_raw();
    let fence_raw = fence.as_raw();
    let ready1 = std::sync::Arc::new(std::sync::Barrier::new(2));
    let ready1_bg = ready1.clone();
    let signaler = std::thread::spawn(move || {
        ready1_bg.wait();
        std::thread::sleep(Duration::from_millis(5));
        // SAFETY: `ctx4`, `ctx`, and `fence` outlive the joined `signaler` thread.
        let ctx4_bg = unsafe { ComPtr::<ID3D11DeviceContext4>::from_borrowed(ctx4_raw) }.unwrap();
        // SAFETY: `ctx` outlives the joined `signaler` thread.
        let ctx_bg = unsafe { ComPtr::<ID3D11DeviceContext>::from_borrowed(ctx_raw_bg) }.unwrap();
        // SAFETY: `fence` outlives the joined `signaler` thread.
        let fence_bg = unsafe { ComPtr::<ID3D11Fence>::from_borrowed(fence_raw) }.unwrap();
        assert!(ctx4_bg.signal(&fence_bg, 5) >= 0);
        ctx_bg.flush();
    });
    ready1.wait();
    let t0 = Instant::now();
    let picked = wait_for_free_slot(
        0,
        2,
        None,
        ring_gen,
        Some(&fence),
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
    let ready2 = std::sync::Arc::new(std::sync::Barrier::new(2));
    let ready2_bg = ready2.clone();
    let clearer = std::thread::spawn(move || {
        ready2_bg.wait();
        std::thread::sleep(Duration::from_millis(4));
        // SAFETY: `view` remains mapped until after `clearer.join()`.
        let h = unsafe { RingHeader::from_raw(view_addr as *const u8, BLOCK_SIZE) }.unwrap();
        h.reading.store(NONE, Ordering::SeqCst);
    });
    ready2.wait();
    let t1 = Instant::now();
    let picked2 = wait_for_free_slot(
        0,
        2,
        None,
        ring_gen,
        Some(&fence),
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
        Some(&fence),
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
    // SAFETY: `slot_event`, `view`, and `map` are owned handles created in this test.
    unsafe {
        CloseHandle(slot_event);
        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
        CloseHandle(map);
    }
}

#[test]
fn d3d11_msaa_virtual_swapchain_resolve_resize_and_d3d12_fallback() {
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
    // SAFETY: `factory`, `dev`, and `desc` are valid live test objects.
    let (swap_raw, rw, rh) =
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &desc, true) }
            .expect("D3D11 4x MSAA virtual swapchain created on WARP");
    // SAFETY: `try_create_swap_chain` returned an owned `IDXGISwapChain4` pointer.
    let swap = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_raw) }.unwrap();
    assert_eq!((rw, rh), (w, h));

    // GetBuffer(0) returns an MSAA ID3D11Texture2D with sample_count == 4.
    let msaa_buf = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let tex_desc = msaa_buf.desc();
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
    let rtv = dev.create_render_target_view(&msaa_buf).unwrap();
    ctx.clear_render_target_view(&rtv, &[1.0f32, 0.0, 1.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    let pub0 = capture::published().expect("MSAA frame 0 published");
    assert_eq!((pub0.slot, pub0.ready), (0, 1));

    // Verify resolved non-MSAA shared ring texture on a second WARP D3D11 device.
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
    let start = Instant::now();
    while opened_fence.completed_value() < pub0.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(opened_fence.completed_value() >= pub0.ready);
    let px0 = d3d11::read_pixels(d2.as_raw(), d2_ctx.as_raw(), opened_tex0.as_raw(), w, h);
    assert_eq!(
        px0[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff00ff,
        "resolved MSAA magenta pixel arrived"
    );

    // ResizeBuffers recreates the MSAA backbuffer with the new dimensions and format.
    drop(rtv);
    drop(msaa_buf);
    assert_eq!(swap.resize_buffers(2, 64, 32, 87, 0), S_OK);
    let msaa_buf2 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let tex_desc2 = msaa_buf2.desc();
    assert_eq!(
        (
            tex_desc2.width,
            tex_desc2.height,
            tex_desc2.format,
            tex_desc2.sample_count
        ),
        (64, 32, 87, 4)
    );
    let rtv2 = dev.create_render_target_view(&msaa_buf2).unwrap();
    ctx.clear_render_target_view(&rtv2, &[0.0f32, 1.0, 1.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    let pub1 = capture::published().expect("resized MSAA frame published");
    assert_eq!(pub1.slot, 0);

    let (h_tex_r0, h_fence_r) = {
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
    let opened_tex_r0 = dev1
        .open_shared_resource1::<ID3D11Texture2D>(h_tex_r0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let opened_fence_r = dev5.open_shared_fence(h_fence_r).unwrap();
    let start2 = Instant::now();
    while opened_fence_r.completed_value() < pub1.ready && start2.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    let px1 = d3d11::read_pixels(d2.as_raw(), d2_ctx.as_raw(), opened_tex_r0.as_raw(), 64, 32);
    assert_eq!(
        px1[(16 * 64 + 32) as usize] & 0x00ff_ffff,
        0x00ffff,
        "resized MSAA cyan pixel arrived"
    );

    // D3D12 MSAA must still return None cleanly.
    let f4 = factory.query::<IDXGIFactory4>().unwrap();
    let adapter = f4.enum_warp_adapter().unwrap();
    let d3d12_mod = com::load("d3d12.dll");
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    // SAFETY: `D3D12CreateDevice` exported by `d3d12.dll` matches `Create12`.
    let c12: Create12 =
        unsafe { std::mem::transmute(com::proc(d3d12_mod, c"D3D12CreateDevice").unwrap()) };
    let mut dev12_raw = 0usize;
    // SAFETY: `adapter` is valid and `dev12_raw` is a valid out-pointer.
    assert!(unsafe { c12(adapter.as_raw(), 0xb000, &IID_ID3D12DEVICE, &mut dev12_raw) } >= 0);
    // SAFETY: `D3D12CreateDevice` returned an owned `ID3D12Device` pointer.
    let dev12 = unsafe { ComPtr::<ID3D12Device>::from_raw(dev12_raw) }.unwrap();
    let queue12 = dev12.create_command_queue(&[0u32; 4]).unwrap();
    assert!(
        // SAFETY: `factory`, `queue12`, and `desc` are valid live test objects.
        unsafe { try_create_swap_chain(factory.as_raw(), queue12.as_raw(), &desc, true) }.is_none(),
        "D3D12 MSAA falls back to None"
    );

    capture::configure(false, None, None);
}

#[test]
fn drop_closes_slot_event_handle() {
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    const WAIT_FAILED: u32 = 0xFFFF_FFFF;

    // SAFETY: Null parameters create an unnamed auto-reset event.
    let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!slot_event.is_null());
    // SAFETY: `slot_event` is a valid event handle owned by this test.
    assert_eq!(unsafe { WaitForSingleObject(slot_event, 0) }, WAIT_TIMEOUT);

    let inner = VirtualSwapChainInner {
        factory: None,
        device: None,
        backend: Backend::D3d12 {
            queue: None,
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
        // SAFETY: Checking that `VirtualSwapChainInner::drop` closed `slot_event` (returns WAIT_FAILED).
        unsafe { WaitForSingleObject(slot_event, 0) },
        WAIT_FAILED,
        "VirtualSwapChainInner::drop must close slot_event"
    );
}

#[test]
fn private_data_interface_releases_outside_lock_and_writes_unaligned() {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[repr(C)]
    struct ReentrantUnkVtbl {
        qi: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
        add_ref: unsafe extern "system" fn(usize) -> u32,
        release: unsafe extern "system" fn(usize) -> u32,
    }

    #[repr(C)]
    struct ReentrantUnk {
        vtable: *const ReentrantUnkVtbl,
        refs: AtomicU32,
        swapchain: usize,
        reentered_hr: AtomicU32,
    }

    unsafe extern "system" fn fake_qi(_this: usize, _riid: *const Guid, out: *mut usize) -> i32 {
        if !out.is_null() {
            // SAFETY: Caller checked `out` is non-null.
            unsafe { *out = 0 };
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn fake_add_ref(this: usize) -> u32 {
        // SAFETY: `this` points to a live `ReentrantUnk` for the duration of the test.
        let obj = unsafe { &*(this as *const ReentrantUnk) };
        obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn fake_release(this: usize) -> u32 {
        // SAFETY: `this` points to a live `ReentrantUnk` for the duration of the test.
        let obj = unsafe { &*(this as *const ReentrantUnk) };
        let prev = obj.refs.fetch_sub(1, Ordering::AcqRel);
        // Re-enter the swapchain's private data while releasing: deadlocks if `com.inner` is held.
        let mut sz = 0u32;
        let probe_key = Guid(0xdead_beef, 1, 2, [3; 8]);
        // SAFETY: `obj.swapchain` points to the live stack-allocated `VirtualSwapChainCom`.
        let hr = unsafe {
            (VTABLE.get_private_data)(obj.swapchain, &probe_key, &mut sz, std::ptr::null_mut())
        };
        obj.reentered_hr.store(hr as u32, Ordering::Release);
        prev.saturating_sub(1)
    }

    static FAKE_VTBL: ReentrantUnkVtbl = ReentrantUnkVtbl {
        qi: fake_qi,
        add_ref: fake_add_ref,
        release: fake_release,
    };

    let com = VirtualSwapChainCom {
        vtable: &VTABLE,
        refcount: AtomicU32::new(1),
        inner: peerparty_base::sync::traced::Mutex::new(
            "test.vsc.private_data",
            VirtualSwapChainInner {
                factory: None,
                device: None,
                backend: Backend::D3d12 {
                    queue: None,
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
                slot_event: std::ptr::null_mut(),
                reported_epoch: 0,
                current_slot: 0,
                present_count: 0,
                last_vsync_at: None,
                private_data: Vec::new(),
            },
        ),
    };
    let this = (&com as *const VirtualSwapChainCom) as usize;
    let obj = ReentrantUnk {
        vtable: &FAKE_VTBL,
        refs: AtomicU32::new(1),
        swapchain: this,
        reentered_hr: AtomicU32::new(0),
    };
    let unk_raw = (&obj as *const ReentrantUnk) as usize;
    let key = Guid(0x1122_3344, 5, 6, [7; 8]);

    // Non-zero size with null data must return E_INVALIDARG.
    assert_eq!(
        // SAFETY: `this` and `key` are valid stack locals.
        unsafe { (VTABLE.set_private_data)(this, &key, 4, std::ptr::null()) },
        E_INVALIDARG
    );

    assert_eq!(
        // SAFETY: `this`, `key`, and `unk_raw` are valid live stack locals.
        unsafe { (VTABLE.set_private_data_interface)(this, &key, unk_raw) },
        S_OK
    );
    assert_eq!(obj.refs.load(Ordering::Acquire), 2);

    // GetPrivateData with an unaligned byte buffer must succeed without UB.
    let mut raw_buf = [0u8; std::mem::size_of::<usize>() + 1];
    // SAFETY: `raw_buf` has length `size_of::<usize>() + 1`, so `add(1)` is in-bounds.
    let unaligned_ptr = unsafe { raw_buf.as_mut_ptr().add(1) }.cast::<c_void>();
    let mut size = std::mem::size_of::<usize>() as u32;
    assert_eq!(
        // SAFETY: `this`, `key`, `size`, and `unaligned_ptr` are valid for `size` bytes.
        unsafe { (VTABLE.get_private_data)(this, &key, &mut size, unaligned_ptr) },
        S_OK
    );
    assert_eq!(size, std::mem::size_of::<usize>() as u32);
    assert_eq!(
        // SAFETY: `unaligned_ptr` points to `size_of::<usize>()` initialized bytes in `raw_buf`.
        unsafe { unaligned_ptr.cast::<usize>().read_unaligned() },
        unk_raw
    );
    assert_eq!(obj.refs.load(Ordering::Acquire), 3);

    // Clearing the interface drops the stored ComPtr outside `com.inner`, allowing reentrant calls.
    assert_eq!(
        // SAFETY: `this` and `key` are valid stack locals; null clears the interface entry.
        unsafe { (VTABLE.set_private_data_interface)(this, &key, 0) },
        S_OK
    );
    assert_eq!(
        obj.reentered_hr.load(Ordering::Acquire),
        DXGI_ERROR_NOT_FOUND as u32
    );
    assert_eq!(obj.refs.load(Ordering::Acquire), 2);
}
