use std::sync::atomic::Ordering;

use super::super::capture::{self, D3d11Capture, D3d12Frames};
use super::super::d3d11;
use super::dxgi_state::{DxgiState, HeldDevice, State, evict_swap_nonblocking};
use super::dxgi_tables::SwapStateTable;
use super::*;
use crate::video::com::{Guid, ID3D12Device};

#[test]
fn early_guard_restores_nested_reentrancy_flag() {
    assert!(!EARLY.with(|e| e.get()));
    {
        let _outer = super::super::FlagGuard::enter(&EARLY);
        assert!(EARLY.with(|e| e.get()));
        {
            let _inner = super::super::FlagGuard::enter(&EARLY);
            assert!(EARLY.with(|e| e.get()));
        }
        assert!(
            EARLY.with(|e| e.get()),
            "outer guard still active after inner drop"
        );
    }
    assert!(!EARLY.with(|e| e.get()), "flag cleared after outer drop");
}

/// What a game set sticks to its swap chain until one is made at the same address;
/// without it a float swap chain is scRGB and the rest sRGB.
#[test]
fn colour_spaces_follow_their_swap_chain() {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB};
    let (a, b) = (0x7000_1230usize, 0x7000_4560usize);
    assert_eq!(color_space(a, 24), COLOR_SPACE_SRGB);
    assert_eq!(color_space(a, 10), COLOR_SPACE_SCRGB);
    note_color_space(a, COLOR_SPACE_HDR10);
    assert_eq!(color_space(a, 24), COLOR_SPACE_HDR10);
    assert_eq!(
        color_space(b, 24),
        COLOR_SPACE_SRGB,
        "another swap chain's own"
    );
    note_color_space(a, COLOR_SPACE_SRGB);
    assert_eq!(color_space(a, 24), COLOR_SPACE_SRGB, "HDR turned off");
    note_color_space(a, COLOR_SPACE_HDR10);
    forget(a);
    assert_eq!(
        color_space(a, 24),
        COLOR_SPACE_SRGB,
        "a new swap chain where it was"
    );
}

#[test]
fn present_hook_draws_the_shared_frame() {
    use windows_sys::Win32::System::Memory::*;
    let _turn = capture::tests::scoped_capture_test();
    let (w, h) = (64u32, 64u32);
    let name = format!(r"Local\peerparty-frame-test-{}", std::process::id());
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let size = peerparty_protocol::shm::block_size((w * h) as usize).unwrap();
    // SAFETY: `wide` is a NUL-terminated UTF-16 name and `size` fits in `u32`.
    let map = unsafe {
        CreateFileMappingW(
            windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            size as u32,
            wide.as_ptr(),
        )
    };
    assert!(!map.is_null());
    // SAFETY: `map` is a valid read/write file mapping of length `size`.
    let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size) }.Value as *mut u32;
    struct OverlayCleanup {
        map: windows_sys::Win32::Foundation::HANDLE,
        view: *mut u32,
        size: usize,
    }
    impl Drop for OverlayCleanup {
        fn drop(&mut self) {
            // SAFETY: `self.view` remains mapped until `UnmapViewOfFile` below.
            if let Some(h) = unsafe {
                peerparty_protocol::shm::FrameHeader::from_raw(self.view as *const u8, self.size)
            } {
                h.publish(&peerparty_protocol::shm::FrameWrite::default(), || {});
            }
            super::super::overlay::detach();
            // SAFETY: `self.view` was returned by `MapViewOfFile` and `self.map` by `CreateFileMappingW`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut _,
                });
                windows_sys::Win32::Foundation::CloseHandle(self.map);
            }
        }
    }
    let _cleanup = OverlayCleanup { map, view, size };
    // SAFETY: `view` points to a mapped buffer of `size` bytes initialized by this test.
    let header =
        unsafe { peerparty_protocol::shm::FrameHeader::from_raw(view as *const u8, size) }.unwrap();
    header.init(w * h);
    let frame = peerparty_protocol::shm::FrameWrite {
        visible: true,
        w,
        h,
        ..Default::default()
    };
    header.publish(&frame, || {
        for i in 0..(w * h) as usize {
            // SAFETY: `HEADER_SIZE / 4 + i` is within the mapped buffer sized for `w * h` pixels.
            unsafe { *view.add(peerparty_protocol::shm::HEADER_SIZE / 4 + i) = 0x8080_0000 };
        }
    });
    let _ = com::load("d3d11.dll");
    super::super::attach(&name);
    assert!(HOOKS.present.get().is_some(), "Present hooked");
    let win = HiddenWindow::new().unwrap();
    type Create = unsafe extern "system" fn(
        usize,
        u32,
        usize,
        u32,
        *const u32,
        u32,
        u32,
        *const SwapChainDesc,
        *mut usize,
        *mut usize,
        *mut u32,
        *mut usize,
    ) -> i32;
    // SAFETY: `D3D11CreateDeviceAndSwapChain` export matches the declared ABI signature.
    let create: Create = unsafe {
        std::mem::transmute(
            com::proc(com::module("d3d11.dll"), c"D3D11CreateDeviceAndSwapChain").unwrap(),
        )
    };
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
        buffer_count: 1,
        window: win.0 as usize,
        windowed: 1,
        effect: 1,
        flags: 0,
    };
    let (mut swap_raw, mut dev_raw, mut fl, mut ctx_raw) = (0usize, 0usize, 0u32, 0usize);
    // SAFETY: `desc` and all output pointers are valid for the duration of the call.
    let hr = unsafe {
        create(
            0,
            5,
            0,
            0x20,
            std::ptr::null(),
            0,
            7,
            &desc,
            &mut swap_raw,
            &mut dev_raw,
            &mut fl,
            &mut ctx_raw,
        )
    };
    assert!(hr >= 0);
    // SAFETY: `D3D11CreateDeviceAndSwapChain` succeeded and transferred owning COM pointers.
    let swap = unsafe { ComPtr::<IDXGISwapChain>::from_raw(swap_raw) }.unwrap();
    // SAFETY: Same call transferred ownership of `dev_raw`.
    let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }.unwrap();
    // SAFETY: Same call transferred ownership of `ctx_raw`.
    let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }.unwrap();
    let tex = swap.get_buffer_d3d11(0).unwrap();
    let rtv = dev.create_render_target_view(&tex).unwrap();
    ctx.clear_render_target_view(&rtv, &[0.0, 0.0, 1.0, 1.0]);
    let hr = swap.present(0, 0);
    assert!(hr >= 0, "Present {hr:#x}");
    let px = d3d11::read_pixels(dev.as_raw(), ctx.as_raw(), tex.as_raw(), w, h);
    let p = px[(h / 2 * w + w / 2) as usize];
    let (r, b) = ((p >> 16) & 0xff, p & 0xff);
    assert!(
        (r as i32 - 128).abs() <= 2 && (b as i32 - 127).abs() <= 2,
        "pixel {p:#x}"
    );
    assert_eq!(super::super::api(), "Direct3D 11");
}

/// A Direct3D 12 game whose swap chain was made after the hooks went in (as an Unreal
/// one's is): with no ExecuteCommandLists hook to learn its queue, the queue it made
/// the swap chain on carries the copy, and its frames are published. (The present
/// hook's work is called directly: installing every hook here would race other tests.)
#[test]
fn d3d12_presents_are_copied_for_the_session() {
    use super::super::com::{
        D3d12DeviceExt, DxgiFactory2Ext, DxgiFactory4Ext, IDXGIFactory2, IDXGIFactory4,
        IID_ID3D12DEVICE,
    };
    use peerparty_base::com::d3d11::IDXGIFactory1;
    let _turn = capture::tests::scoped_capture_test();
    let _ = com::load("d3d11.dll");
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` export matches the declared ABI signature.
    let cf: CreateFactory = unsafe {
        std::mem::transmute(com::proc(com::load("dxgi.dll"), c"CreateDXGIFactory1").unwrap())
    };
    let mut factory_raw = 0usize;
    // SAFETY: Valid IID and output pointer.
    assert!(unsafe { cf(&com::IID_IDXGIFACTORY1, &mut factory_raw) } >= 0);
    // SAFETY: `CreateDXGIFactory1` succeeded and transferred ownership of `factory_raw`.
    let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }.unwrap();
    let f2 = factory.query::<IDXGIFactory2>().unwrap();
    let f4 = factory.query::<IDXGIFactory4>().unwrap();
    let adapter = f4.enum_warp_adapter().unwrap();
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    // SAFETY: `D3D12CreateDevice` export matches the declared ABI signature.
    let c12: Create12 = unsafe {
        std::mem::transmute(com::proc(com::load("d3d12.dll"), c"D3D12CreateDevice").unwrap())
    };
    let mut dev_raw = 0usize;
    // SAFETY: Valid adapter pointer, feature level, IID, and output pointer.
    assert!(unsafe { c12(adapter.as_raw(), 0xb000, &IID_ID3D12DEVICE, &mut dev_raw) } >= 0);
    // SAFETY: `D3D12CreateDevice` succeeded and transferred ownership of `dev_raw`.
    let dev = unsafe { ComPtr::<ID3D12Device>::from_raw(dev_raw) }.unwrap();
    let queue = dev.create_command_queue(&[0u32; 4]).unwrap();
    let win = HiddenWindow::new().unwrap();
    // DXGI_SWAP_CHAIN_DESC1: 64x32 BGRA, 2 buffers, flip-discard.
    let desc: [u32; 12] = [64, 32, 87, 0, 1, 0, 0x20, 2, 0, 4, 0, 0];
    let swap = f2
        .create_swap_chain_for_hwnd(queue.as_raw(), win.0 as usize, &desc)
        .expect("CreateSwapChainForHwnd");
    // What fullscreen.rs's CreateSwapChainForHwnd hook notes.
    d3d12::note_swap(swap.as_raw(), queue.as_raw());
    assert_eq!(
        d3d12::swap_queue(swap.as_raw()).map(|q| q.raw()),
        Some(queue.as_raw())
    );
    for _ in 0..3 {
        on_present(swap.as_raw(), false);
        let hr = swap.present(0, 0);
        assert!(hr >= 0, "Present {hr:#x}");
    }
    let p = capture::published().expect("a Direct3D 12 frame published for the session");
    assert!(p.ready > 0);
    capture::configure(false, None, None);
    // The swap chain's state goes with it.
    crate::sys::lock(&STATE.states).remove(swap.as_raw());
}

/// Destroying a wrapped game window (`WM_DESTROY`/`WM_NCDESTROY`) releases its swap
/// chain state and Direct3D 12 command-queue refs before the game tears down its device.
#[test]
fn wm_ncdestroy_releases_d3d12_swap_chain_state() {
    use super::super::com::{
        D3d12DeviceExt, DxgiFactory2Ext, DxgiFactory4Ext, IDXGIFactory2, IDXGIFactory4,
        IID_ID3D12DEVICE,
    };
    use peerparty_base::com::d3d11::IDXGIFactory1;
    let _turn = capture::tests::scoped_capture_test();
    let _ = com::load("d3d11.dll");
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` export matches the declared ABI signature.
    let cf: CreateFactory = unsafe {
        std::mem::transmute(com::proc(com::load("dxgi.dll"), c"CreateDXGIFactory1").unwrap())
    };
    let mut factory_raw = 0usize;
    // SAFETY: Valid IID and output pointer.
    assert!(unsafe { cf(&com::IID_IDXGIFACTORY1, &mut factory_raw) } >= 0);
    // SAFETY: `CreateDXGIFactory1` succeeded and transferred ownership of `factory_raw`.
    let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }.unwrap();
    let f2 = factory.query::<IDXGIFactory2>().unwrap();
    let f4 = factory.query::<IDXGIFactory4>().unwrap();
    let adapter = f4.enum_warp_adapter().unwrap();
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    // SAFETY: `D3D12CreateDevice` export matches the declared ABI signature.
    let c12: Create12 = unsafe {
        std::mem::transmute(com::proc(com::load("d3d12.dll"), c"D3D12CreateDevice").unwrap())
    };
    let mut dev_raw = 0usize;
    // SAFETY: Valid adapter pointer, feature level, IID, and output pointer.
    assert!(unsafe { c12(adapter.as_raw(), 0xb000, &IID_ID3D12DEVICE, &mut dev_raw) } >= 0);
    // SAFETY: `D3D12CreateDevice` succeeded and transferred ownership of `dev_raw`.
    let dev = unsafe { ComPtr::<ID3D12Device>::from_raw(dev_raw) }.unwrap();
    let queue = dev.create_command_queue(&[0u32; 4]).unwrap();
    let win = HiddenWindow::new().unwrap();
    let hwnd = win.0 as usize;

    let desc: [u32; 12] = [64, 32, 87, 0, 1, 0, 0x20, 2, 0, 4, 0, 0];
    let swap = f2
        .create_swap_chain_for_hwnd(queue.as_raw(), hwnd, &desc)
        .expect("CreateSwapChainForHwnd");
    d3d12::note_swap(swap.as_raw(), queue.as_raw());
    on_present(swap.as_raw(), false);
    assert!(crate::sys::lock(&STATE.states).any(|s| s.swap == swap.as_raw() && s.window == hwnd));
    assert_eq!(
        d3d12::swap_queue(swap.as_raw()).map(|q| q.raw()),
        Some(queue.as_raw())
    );

    // Simulate WM_NCDESTROY cleanup via window_destroyed.
    drop(win);
    super::window_destroyed(hwnd);
    assert!(
        !crate::sys::lock(&STATE.states).any(|s| s.swap == swap.as_raw()),
        "swap chain state released"
    );
    assert!(
        d3d12::swap_queue(swap.as_raw()).is_none(),
        "D3D12 swap queue released"
    );

    capture::configure(false, None, None);
}

#[test]
fn swap_state_table_lookup_lru_eviction_and_window_cleanup() {
    #[derive(Debug, PartialEq, Eq)]
    struct Dummy {
        swap: usize,
        window: usize,
        tag: u32,
    }
    let mut table = SwapStateTable::new(MAX_STATES);
    let mut evicted = Vec::new();
    for i in 1..=MAX_STATES {
        table.insert(
            i,
            Dummy {
                swap: i,
                window: if i <= 2 { 0xA } else { 0xB },
                tag: i as u32,
            },
            &mut evicted,
        );
    }
    assert!(evicted.is_empty());
    // Touch swap 1 so swap 2 becomes least recently used.
    assert_eq!(table.get_mut(1).map(|d| d.tag), Some(1));
    // Inserting swap 5 evicts swap 2 (not swap 1).
    table.insert(
        5,
        Dummy {
            swap: 5,
            window: 0xC,
            tag: 5,
        },
        &mut evicted,
    );
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].swap, 2);
    assert!(table.get_mut(2).is_none());
    assert!(table.get_mut(1).is_some());

    // Replacing an existing swap (device changed at same address) evicts the old entry.
    evicted.clear();
    let replaced = table.insert(
        1,
        Dummy {
            swap: 1,
            window: 0xA,
            tag: 99,
        },
        &mut evicted,
    );
    assert_eq!(replaced.tag, 99);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].tag, 1);

    // Window cleanup removes all states bound to window 0xB.
    let removed = table.remove_where(|d| d.window == 0xB);
    assert_eq!(removed.len(), 2);
    assert!(!table.any(|d| d.window == 0xB));
    assert_eq!(table.len(), 2);
}

#[test]
fn color_space_table_bounded_eviction_and_seqlock_cache() {
    let state = DxgiState::new();
    assert_eq!(state.lookup_color_space(0x10), None);
    for i in 1..=MAX_COLOR_SPACES {
        state.note_color_space(0x100 + i, i as u32);
    }
    // Most recent entry hits the lock-free seqlock cache.
    assert_eq!(
        state.lookup_color_space(0x100 + MAX_COLOR_SPACES),
        Some(MAX_COLOR_SPACES as u32)
    );
    // Older entry falls back to the table.
    assert_eq!(state.lookup_color_space(0x101), Some(1));
    // Exceeding MAX_COLOR_SPACES evicts the oldest entry (0x101).
    state.note_color_space(0x999, 12);
    assert_eq!(state.lookup_color_space(0x101), None);
    assert_eq!(state.lookup_color_space(0x999), Some(12));
    // Forgetting the cached entry invalidates the seqlock cache.
    state.forget_color_space(0x999);
    assert_eq!(state.lookup_color_space(0x999), None);
    // Forgetting all remaining entries clears has_color_spaces.
    for i in 2..=MAX_COLOR_SPACES {
        state.forget_color_space(0x100 + i);
    }
    assert!(!state.has_color_spaces.load(Ordering::Acquire));
}

#[test]
fn device_removed_hresults_are_detected() {
    assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_REMOVED));
    assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_RESET));
    assert!(!is_device_removed_hr(0));
    assert!(!is_device_removed_hr(OCCLUDED));
    assert!(!is_device_removed_hr(E_FAIL));
}

#[test]
fn forget_and_nonblocking_evict_clear_swap_state_and_color_space() {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SRGB};
    let _turn = capture::tests::scoped_capture_test();
    let swap_a = 0x7100_1110usize;
    let swap_b = 0x7100_2220usize;
    {
        let mut evicted = Vec::new();
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        st.insert(
            swap_a,
            State {
                swap: swap_a,
                epoch: 101,
                resize_gen: 0,
                in_present: 0,
                window: 0,
                kind: Kind::Other,
                drawer: None,
                capture11: D3d11Capture::default(),
                capture12: D3d12Frames::default(),
                _device: HeldDevice::Other,
            },
            &mut evicted,
        );
        st.insert(
            swap_b,
            State {
                swap: swap_b,
                epoch: 102,
                resize_gen: 0,
                in_present: 0,
                window: 0,
                kind: Kind::Other,
                drawer: None,
                capture11: D3d11Capture::default(),
                capture12: D3d12Frames::default(),
                _device: HeldDevice::Other,
            },
            &mut evicted,
        );
    }
    note_color_space(swap_a, COLOR_SPACE_HDR10);
    note_color_space(swap_b, COLOR_SPACE_HDR10);

    forget(swap_a);
    assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_a));
    assert_eq!(color_space(swap_a, 24), COLOR_SPACE_SRGB);

    // A stale epoch callback for a reused address must NOT evict the live swap chain.
    evict_swap_nonblocking(swap_b, 99);
    assert!(crate::sys::lock(&STATE.states).any(|s| s.swap == swap_b));
    assert_eq!(color_space(swap_b, 24), COLOR_SPACE_HDR10);

    evict_swap_nonblocking(swap_b, 102);
    assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_b));
    assert_eq!(color_space(swap_b, 24), COLOR_SPACE_SRGB);
}

#[test]
fn in_present_only_true_during_real_present() {
    assert!(!in_present());
    {
        let _outer = super::super::FlagGuard::enter(&IN_PRESENT);
        assert!(
            !in_present(),
            "on_present submissions must not mark in_present()"
        );
        {
            let _real = super::super::FlagGuard::enter(&IN_REAL_PRESENT);
            assert!(in_present());
        }
        assert!(!in_present());
    }
    assert!(!in_present());
}

#[test]
fn nonblocking_evict_queues_and_drains_when_states_contended() {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SRGB};
    let _turn = capture::tests::scoped_capture_test();
    let swap_c = 0x7100_3330usize;
    note_color_space(swap_c, COLOR_SPACE_HDR10);
    {
        let mut evicted = Vec::new();
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        st.insert(
            swap_c,
            State {
                swap: swap_c,
                epoch: 103,
                resize_gen: 0,
                in_present: 0,
                window: 0,
                kind: Kind::Other,
                drawer: None,
                capture11: D3d11Capture::default(),
                capture12: D3d12Frames::default(),
                _device: HeldDevice::Other,
            },
            &mut evicted,
        );
        // Simulate a stale epoch callback and a matching destruction callback while held.
        evict_swap_nonblocking(swap_c, 98);
        evict_swap_nonblocking(swap_c, 103);
        assert!(st.peek_mut(swap_c).is_some());
    }
    drain_pending_evicts();
    assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_c));
    assert_eq!(color_space(swap_c, 24), COLOR_SPACE_SRGB);
}

#[test]
fn nonblocking_evict_drains_color_space_when_only_color_spaces_contended() {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SRGB};
    let _turn = capture::tests::scoped_capture_test();
    let swap_d = 0x7100_4440usize;
    note_color_space(swap_d, COLOR_SPACE_HDR10);
    {
        let mut evicted = Vec::new();
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        st.insert(
            swap_d,
            State {
                swap: swap_d,
                epoch: 104,
                resize_gen: 0,
                in_present: 0,
                window: 0,
                kind: Kind::Other,
                drawer: None,
                capture11: D3d11Capture::default(),
                capture12: D3d12Frames::default(),
                _device: HeldDevice::Other,
            },
            &mut evicted,
        );
    }
    {
        let _cs_guard = lock_ordered(
            &STATE.color_spaces,
            LockLevel::Video,
            "video.dxgi.color_spaces",
        );
        // State is removed immediately, while color-space cleanup is deferred to pending_evicts.
        evict_swap_nonblocking(swap_d, 104);
        assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_d));
    }
    drain_pending_evicts();
    assert_eq!(color_space(swap_d, 24), COLOR_SPACE_SRGB);
}

#[test]
fn deferred_evict_preserves_recycled_swapchain_color_space() {
    use peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
    let _turn = capture::tests::scoped_capture_test();
    let swap_e = 0x7100_5550usize;
    note_color_space(swap_e, COLOR_SPACE_HDR10);
    {
        let mut evicted = Vec::new();
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        st.insert(
            swap_e,
            State {
                swap: swap_e,
                epoch: 105,
                resize_gen: 0,
                in_present: 0,
                window: 0,
                kind: Kind::Other,
                drawer: None,
                capture11: D3d11Capture::default(),
                capture12: D3d12Frames::default(),
                _device: HeldDevice::Other,
            },
            &mut evicted,
        );
    }
    {
        let _cs_guard = lock_ordered(
            &STATE.color_spaces,
            LockLevel::Video,
            "video.dxgi.color_spaces",
        );
        // Old swap chain A is removed from `states`; color-space cleanup is deferred.
        evict_swap_nonblocking(swap_e, 105);
        assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_e));
    }
    // New swap chain B is created at recycled address `swap_e` and sets HDR10 before its first on_present.
    note_color_space(swap_e, COLOR_SPACE_HDR10);
    drain_pending_evicts();
    assert_eq!(color_space(swap_e, 24), COLOR_SPACE_HDR10);

    // A deferred full-state evict for a recycled epoch not present in `states` must not wipe B's color space.
    STATE.queue_pending_evict(swap_e, 105);
    drain_pending_evicts();
    assert_eq!(color_space(swap_e, 24), COLOR_SPACE_HDR10);
    STATE.forget_color_space(swap_e);
}
