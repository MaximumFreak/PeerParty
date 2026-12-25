use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, IDXGIFactory1,
    Texture2dDesc as D3d11Texture2dDesc,
};
use peerparty_base::com::{ComIid, ComPtr, Guid};
use peerparty_base::sync::traced::Mutex;
use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{RingHeader, SLOTS};
use peerparty_protocol::ipc::SurfaceMsg;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::super::com;
use super::super::d3d12::d3d12_com::{
    D3d11Device1Ext, D3d11Device5Ext, D3d12CommandQueueExt, D3d12DescriptorHeapExt, D3d12DeviceExt,
    D3d12GraphicsCommandListExt, DxgiFactory4Ext, HeapProperties, ID3D11Device1, ID3D12Device,
    IDXGIFactory4,
};
use super::cloak::{CLOAK, should_cloak_pane};
use super::d3d12::{STATE_COMMON, barrier};
use super::link::{open_link, open_ring, with_ring};
use super::pace::{PACE, pace_timeout_ms};
use super::ring::{TAKE_OVER_MS, slot_wait_info_in_ring};
use super::state::{FrameTimeWindow, typed};
use super::*;

fn warp() -> (ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>) {
    let m = com::load("d3d11.dll");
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
    // SAFETY: `D3D11CreateDevice` exported by `d3d11.dll` matches the `Create` ABI.
    let create: Create =
        unsafe { std::mem::transmute(com::proc(m, c"D3D11CreateDevice").unwrap()) };
    let (mut device, mut ctx, mut fl) = (0usize, 0usize, 0u32);
    // SAFETY: Output pointers are valid writable locals and feature level pointer is null.
    let hr = unsafe {
        create(
            0,
            5,
            0,
            0x20,
            std::ptr::null(),
            0,
            7,
            &mut device,
            &mut fl,
            &mut ctx,
        )
    };
    assert!(hr >= 0, "D3D11CreateDevice {hr:#x}");
    // SAFETY: `D3D11CreateDevice` succeeded and returned an owned `ID3D11Device` pointer.
    let device = unsafe { ComPtr::<ID3D11Device>::from_raw(device) }.expect("WARP device");
    // SAFETY: `D3D11CreateDevice` succeeded and returned an owned `ID3D11DeviceContext` pointer.
    let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx) }.expect("WARP ctx");
    (device, ctx)
}

/// The tests that link to a ring block take turns (the link is one per process).
static SERIAL: Mutex<()> = Mutex::new("video.capture.serial", ());

/// RAII guard that serializes tests mutating process-global `capture` state and
/// resets `STATE`, `PACE`, and `CLOAK` on entry and on drop (including across panics).
#[must_use = "dropping the guard releases capture test serialization and resets global state"]
pub(crate) struct CaptureTestGuard {
    _turn: peerparty_base::sync::traced::MutexGuard<'static, ()>,
}

impl CaptureTestGuard {
    pub(crate) fn new() -> Self {
        let turn = crate::sys::lock(&SERIAL);
        reset();
        Self { _turn: turn }
    }
}

impl Drop for CaptureTestGuard {
    fn drop(&mut self) {
        reset();
    }
}

/// Acquires [`CaptureTestGuard`] for a test that mutates process-global capture state.
pub(crate) fn scoped_capture_test() -> CaptureTestGuard {
    CaptureTestGuard::new()
}

/// A ring block of this process's own, as the session makes one.
pub(crate) fn session_ring() -> (HANDLE, String) {
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
    };
    let name = format!(
        r"Local\peerparty-ring-test-{}-{}",
        std::process::id(),
        next_generation()
    );
    // SAFETY: `wide(&name)` is a valid NUL-terminated UTF-16 string and security attrs are null.
    let map = unsafe {
        CreateFileMappingW(
            windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            4096,
            wide(&name).as_ptr(),
        )
    };
    assert!(!map.is_null());
    // SAFETY: `map` is a valid 4096-byte pagefile-backed mapping handle created above.
    let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 4096) }.Value as *mut u8;
    // SAFETY: `view` points to a valid 4096-byte writable mapping for the ring header.
    unsafe { RingHeader::from_raw(view, 4096) }.unwrap().init();
    (map, name)
}

/// A ring block in a file of its own (`ShmBacking::FileMmap`), as a Linux session
/// makes one: its `file:` name, and the file's directory (deleted after).
pub(crate) fn session_ring_file() -> (String, TempDir) {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-ring-test-{}-{}",
        std::process::id(),
        next_generation()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ring");
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let (map, _) = open_ring(&format!("file:{}", path.display())).expect("the ring file maps");
    // SAFETY: `map` is a valid 4096-byte file mapping handle returned by `open_ring`.
    let view = unsafe {
        windows_sys::Win32::System::Memory::MapViewOfFile(
            map,
            windows_sys::Win32::System::Memory::FILE_MAP_ALL_ACCESS,
            0,
            0,
            4096,
        )
    }
    .Value as *mut u8;
    // SAFETY: `view` points to a valid 4096-byte writable mapping for the ring header.
    unsafe { RingHeader::from_raw(view, 4096) }.unwrap().init();
    (format!("file:{}", path.display()), TempDir(dir))
}

/// A directory removed when dropped.
pub(crate) struct TempDir(pub std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The pixel file a test's frames went into: its slot `slot`'s first `n` bytes.
pub(crate) fn pixel_slot(
    dir: &std::path::Path,
    slot: usize,
    slot_bytes: usize,
    n: usize,
) -> Vec<u8> {
    let f = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_string_lossy().starts_with("pixels-"))
        .expect("a pixel file");
    let bytes = std::fs::read(f.path()).unwrap();
    bytes[slot * slot_bytes..slot * slot_bytes + n].to_vec()
}

/// A game that goes back to an earlier swap chain: its set, reported before the
/// other's, is drawn again once the other has gone quiet, and not before.
#[test]
fn an_earlier_set_presenting_again_is_drawn_again() {
    let _turn = scoped_capture_test();
    let (_map, name) = session_ring();
    configure(true, Some(&name), None);
    let (a, b) = (next_generation(), next_generation());
    for g in [a, b] {
        send_surface(SurfaceMsg {
            generation: g,
            width: 4,
            height: 4,
            ..SurfaceMsg::default()
        });
    }
    publish(a, 0, 1);
    assert!(
        published().is_none(),
        "set b was just reported: a's frame isn't drawn"
    );
    publish(b, 1, 1);
    assert_eq!(published().map(|p| p.generation), Some(b));
    std::thread::sleep(std::time::Duration::from_millis(TAKE_OVER_MS + 50));
    publish(a, 0, 2);
    assert_eq!(
        published().map(|p| p.generation),
        Some(a),
        "b went quiet: a is reported again and drawn"
    );
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), a);
    publish(b, 2, 2);
    assert_eq!(
        published().map(|p| p.generation),
        Some(a),
        "b presenting once more doesn't take it straight back"
    );
    configure(false, None, None);
    assert_eq!(
        STATE.atomics.current.load(Ordering::Acquire),
        0,
        "a new setup draws no old set"
    );
}

/// A Direct3D 11 frame goes into a shared texture another device opens: the pixels
/// arrive, the content fence reaches the published value, and the slots go round.
#[test]
fn d3d11_frames_reach_another_device() {
    let _turn = scoped_capture_test();
    let (_map, name) = session_ring();
    configure(true, Some(&name), None);
    assert!(enabled());
    let (device, ctx) = warp();
    let (w, h) = (32u32, 16u32);
    let desc = D3d11Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: 87,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: 0x20,
        cpu_access: 0,
        misc: 0,
    };
    let back = device.create_texture_2d(&desc, None).unwrap();
    let rtv = device.create_render_target_view(&back).unwrap();
    ctx.clear_render_target_view(&rtv, &[0.0f32, 1.0, 0.0, 1.0]);

    let mut cap = D3d11Capture::default();
    cap.capture(device.as_raw(), back.as_raw(), 0);
    let ring = cap.ring.as_ref().expect("a ring on WARP");
    assert_eq!(
        (ring.width, ring.height, ring.format),
        (w, h, 90),
        "typeless BGRA"
    );
    let p = with_ring(|r| r.published()).flatten().expect("published");
    assert_eq!((p.generation, p.slot, p.ready), (ring.generation, 0, 1));

    // The session's side: a second device opens the texture and fence by handle.
    let (other, octx) = warp();
    let dev1 = other.query::<ID3D11Device1>().unwrap();
    let tex = dev1
        .open_shared_texture(ring.handles[p.slot])
        .expect("OpenSharedResource1");
    let dev5 = other.query::<ID3D11Device5>().unwrap();
    let fence = dev5
        .open_shared_fence(ring.handles[SLOTS])
        .expect("OpenSharedFence");
    let start = std::time::Instant::now();
    while fence.completed_value() < p.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(
        fence.completed_value() >= p.ready,
        "the content fence got there"
    );
    // Read through a typed copy (the shared texture is typeless).
    let typed_desc = D3d11Texture2dDesc { format: 87, ..desc };
    let plain = other.create_texture_2d(&typed_desc, None).unwrap();
    octx.copy_resource(&plain, &tex);
    let px = super::super::d3d11::read_pixels(other.as_raw(), octx.as_raw(), plain.as_raw(), w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x00ff00,
        "green arrived"
    );

    // The next frame goes to slot 1 (slot 0 is newest); with the compositor then
    // sampling slot 1, the one after goes to slot 2.
    cap.capture(device.as_raw(), back.as_raw(), 0);
    let p1 = with_ring(|r| r.published()).flatten().unwrap();
    assert_eq!(p1.slot, 1);
    with_ring(|r| r.take(p1.generation)).flatten().unwrap();
    cap.capture(device.as_raw(), back.as_raw(), 0);
    assert_eq!(with_ring(|r| r.published()).flatten().unwrap().slot, 2);

    // The same buffers again (a game resizing them without changing anything) keep
    // the set; a resize makes a new generation.
    assert_eq!(
        cap.ring.as_ref().unwrap().generation,
        p.generation,
        "the same set"
    );
    let small = D3d11Texture2dDesc {
        width: 8,
        height: 8,
        ..desc
    };
    let back2 = device.create_texture_2d(&small, None).unwrap();
    cap.capture(device.as_raw(), back2.as_raw(), 0);

    let g2 = cap.ring.as_ref().unwrap().generation;
    assert!(g2 > p.generation);
    configure(false, None, None);
    drop(cap);
}

/// Asked for pixels, a Direct3D 11 frame is read back through a staging texture,
/// without waiting, and lands in the pixel file a present or two later.
#[test]
fn d3d11_frames_are_read_back_into_pixels() {
    let _turn = scoped_capture_test();
    let (ring, dir) = session_ring_file();
    configure_as(true, Some(&ring), None, None, true);
    assert!(pixels());
    assert!(pixel_dir().is_some_and(|d| !d.is_empty()));
    let (device, ctx) = warp();
    let (w, h) = (32u32, 16u32);
    let desc = D3d11Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: 87,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: 0x20,
        cpu_access: 0,
        misc: 0,
    };
    let back = device.create_texture_2d(&desc, None).unwrap();
    let rtv = device.create_render_target_view(&back).unwrap();
    ctx.clear_render_target_view(&rtv, &[1.0f32, 0.0, 0.0, 1.0]);
    let mut cap = D3d11Capture::default();
    let start = std::time::Instant::now();
    let p = loop {
        cap.capture(device.as_raw(), back.as_raw(), 0);
        if let Some(p) = with_ring(|r| r.published()).flatten() {
            break p;
        }
        assert!(start.elapsed().as_secs() < 5, "read back within 5 s");
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert!(cap.ring.is_none(), "no shared textures in pixel mode");
    let bytes = pixel_slot(
        &dir.0,
        p.slot,
        peerparty_protocol::frame_ring::slot_bytes(w * 4, h).unwrap(),
        (w * h * 4) as usize,
    );
    let mid = ((h / 2 * w + w / 2) * 4) as usize;
    assert_eq!(
        &bytes[mid..mid + 4],
        &[0, 0, 0xff, 0xff],
        "red (BGRA) in the pixel file"
    );
    configure(false, None, None);
    drop(cap);
}

/// A Direct3D 12 frame (a texture cleared red on a WARP device's queue) goes into a
/// shared committed texture that a Direct3D 11 device opens, as the session does.
#[test]
fn d3d12_frames_reach_a_d3d11_device() {
    let _turn = scoped_capture_test();
    let (_map, name) = session_ring();
    configure(true, Some(&name), None);
    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` exported by `dxgi.dll` matches the `CreateFactory` ABI.
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory = 0usize;
    assert!(
        // SAFETY: `IDXGIFactory1::IID` is valid and `factory` is a writable local pointer.
        unsafe { cf(&IDXGIFactory1::IID, &mut factory) } >= 0
    );
    // SAFETY: `CreateDXGIFactory1` succeeded and returned an owned `IDXGIFactory1`.
    let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory) }.unwrap();
    let f4 = factory.query::<IDXGIFactory4>().unwrap();
    let adapter = f4.enum_warp_adapter().expect("EnumWarpAdapter");
    let d3d12 = com::load("d3d12.dll");
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    // SAFETY: `D3D12CreateDevice` exported by `d3d12.dll` matches the `Create12` ABI.
    let c12: Create12 =
        unsafe { std::mem::transmute(com::proc(d3d12, c"D3D12CreateDevice").unwrap()) };
    let mut dev = 0usize;
    assert!(
        // SAFETY: `adapter` is live, `ID3D12Device::IID` is valid, and `dev` is writable.
        unsafe { c12(adapter.as_raw(), 0xb000, &ID3D12Device::IID, &mut dev) } >= 0
    );
    // SAFETY: `D3D12CreateDevice` succeeded and returned an owned `ID3D12Device`.
    let dev = unsafe { ComPtr::<ID3D12Device>::from_raw(dev) }.unwrap();
    let queue = dev.create_command_queue(&[0u32; 4]).unwrap();
    let (w, h) = (32u32, 16u32);
    let heap = HeapProperties {
        kind: 1,
        cpu_page: 0,
        pool: 0,
        creation_mask: 0,
        visible_mask: 0,
    };
    let desc = ResourceDesc {
        dimension: 3,
        alignment: 0,
        width: w.into(),
        height: h,
        depth: 1,
        mips: 1,
        format: 87,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0x1,
    };
    let buffer = dev
        .create_committed_resource(&heap, 0, &desc, 0x4, 0)
        .expect("the game's buffer");
    let rtv_heap = dev.create_descriptor_heap(&[2u32, 1, 0, 0]).unwrap();
    let handle = rtv_heap.cpu_descriptor_handle_for_heap_start();
    dev.create_render_target_view(&buffer, 0, handle);
    let alloc = dev.create_command_allocator(0).unwrap();
    let list = dev.create_command_list(0, 0, &alloc, 0).unwrap();
    list.clear_render_target_view(handle, &[1.0f32, 0.0, 0.0, 1.0]);
    let to_present = barrier(buffer.as_raw(), 0x4, STATE_COMMON);
    list.resource_barrier(&[to_present]);
    assert!(list.close() >= 0);
    queue.execute_command_list(&list);

    let mut cap = D3d12Capture::new(dev.as_raw(), queue.as_raw(), w, h, typeless(87))
        .expect("shared Direct3D 12 textures on WARP");
    cap.capture(buffer.as_raw());
    let p = with_ring(|r| r.published()).flatten().expect("published");
    assert_eq!((p.generation, p.slot, p.ready), (cap.generation, 0, 1));

    let (other, octx) = warp();
    let dev1 = other.query::<ID3D11Device1>().unwrap();
    let tex = dev1
        .open_shared_texture(cap.handles[p.slot])
        .expect("OpenSharedResource1");
    let dev5 = other.query::<ID3D11Device5>().unwrap();
    let fence = dev5
        .open_shared_fence(cap.handles[SLOTS])
        .expect("OpenSharedFence");
    let start = std::time::Instant::now();
    while fence.completed_value() < p.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(fence.completed_value() >= p.ready);
    let typed_desc = D3d11Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: 87,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: 0x20,
        cpu_access: 0,
        misc: 0,
    };
    let plain = other.create_texture_2d(&typed_desc, None).unwrap();
    octx.copy_resource(&plain, &tex);
    let px = super::super::d3d11::read_pixels(other.as_raw(), octx.as_raw(), plain.as_raw(), w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff0000,
        "red arrived"
    );
    configure(false, None, None);
    drop(cap);
}

#[test]
fn typeless_families() {
    for (f, t) in [
        (28, 27),
        (29, 27),
        (87, 90),
        (91, 90),
        (88, 92),
        (24, 23),
        (10, 9),
        (2, 2),
    ] {
        assert_eq!(typeless(f), t, "{f}");
    }
    for t in [27, 90, 92, 23, 9] {
        assert_eq!(typeless(typed(t)), t);
    }
}

/// Compositor-locked frame pacing: returns immediately (0 ms) when the compositor
/// already advanced `presents` (slow game), wakes right away when the pace event is
/// signalled (fast game), and never stalls past `PACE_TIMEOUT_MS` if unsignalled.
#[test]
fn pace_waits_for_compositor_and_skips_slow_frames() {
    use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_SYNC_WANTED};
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
    let _turn = scoped_capture_test();
    let (_map, ring_name) = session_ring();
    let pace_name = format!(r"Local\peerparty-pace-test-{}", std::process::id());
    // SAFETY: `wide(&pace_name)` is a valid NUL-terminated UTF-16 string and security attrs are null.
    let pace_ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide(&pace_name).as_ptr()) };
    assert!(!pace_ev.is_null());
    configure_as(true, Some(&ring_name), None, Some(&pace_name), false);
    assert!(!sync_active(), "flags not set yet");
    with_ring(|h| {
        h.set_flag(FLAG_SYNC_WANTED, true);
        h.set_flag(FLAG_COMPOSITOR_LIVE, true);
    });
    assert!(sync_active());

    // Slow game: compositor already presented -> 0 ms wait.
    with_ring(|h| h.presented());
    let t0 = std::time::Instant::now();
    pace();
    assert!(t0.elapsed().as_millis() < 15, "slow game must not stall");

    // Fast game: compositor signals pace event in 8 ms -> wakes right away.
    let ev_addr = pace_ev as usize;
    let ready1 = std::sync::Arc::new(std::sync::Barrier::new(2));
    let ready1_bg = ready1.clone();
    let signaler = std::thread::spawn(move || {
        ready1_bg.wait();
        std::thread::sleep(std::time::Duration::from_millis(8));
        // SAFETY: `ev_addr` is the live `pace_ev` handle joined before `CloseHandle`.
        unsafe { SetEvent(ev_addr as HANDLE) };
    });
    ready1.wait();
    let t1 = std::time::Instant::now();
    pace();
    signaler.join().unwrap();
    assert!(t1.elapsed().as_millis() < 100, "woke on pace signal");

    // Unsignalled safety timeout: returns in ~PACE_TIMEOUT_MS, never deadlocks.
    assert_eq!(
        (pace_timeout_ms(1), pace_timeout_ms(2), pace_timeout_ms(3)),
        (35, 70, 105)
    );
    let t2 = std::time::Instant::now();
    pace();
    let ms = t2.elapsed().as_millis();
    assert!((20..200).contains(&ms), "safety timeout bounded ({ms} ms)");

    // Half-rate VSync divisor scales the safety timeout above 35 ms so a 60 Hz / 2
    // compositor present (~33 ms) waits cleanly without timing out early.
    with_ring(|h| h.set_sync_divisor(2));
    let ev_half = pace_ev as usize;
    let ready2 = std::sync::Arc::new(std::sync::Barrier::new(2));
    let ready2_bg = ready2.clone();
    let signaler2 = std::thread::spawn(move || {
        ready2_bg.wait();
        std::thread::sleep(std::time::Duration::from_millis(45));
        // SAFETY: `ev_half` is the live `pace_ev` handle joined before `CloseHandle`.
        unsafe { SetEvent(ev_half as HANDLE) };
    });
    ready2.wait();
    let t_half = std::time::Instant::now();
    pace();
    signaler2.join().unwrap();
    let half_ms = t_half.elapsed().as_millis();
    assert!(
        (38..200).contains(&half_ms),
        "half-rate divisor waited for signal ({half_ms} ms)"
    );
    with_ring(|h| h.set_sync_divisor(1));

    // Explicit FPS cap (40 FPS = 25 ms) paces even with VBlank sync turned off.
    with_ring(|h| {
        h.set_flag(FLAG_SYNC_WANTED, false);
        h.set_pace_us(25_000);
    });
    assert!(!sync_active() && pace_active());
    pace(); // establishes baseline
    let t3 = std::time::Instant::now();
    pace();
    let cap_ms = t3.elapsed().as_millis();
    assert!(
        (18..120).contains(&cap_ms),
        "FPS cap waited ~25 ms ({cap_ms} ms)"
    );

    // Hidden-pane throttle wakes cleanly when unhidden and pace is signalled.
    with_ring(|h| {
        h.set_pace_us(0);
        h.set_flag(peerparty_protocol::frame_ring::FLAG_HIDDEN, true);
    });
    pace(); // establishes hidden baseline
    let ring_name_wake = ring_name.clone();
    let ev_wake = pace_ev as usize;
    let ready3 = std::sync::Arc::new(std::sync::Barrier::new(2));
    let ready3_bg = ready3.clone();
    let unhide = std::thread::spawn(move || {
        ready3_bg.wait();
        std::thread::sleep(std::time::Duration::from_millis(5));
        if let Some(l) = open_link(&ring_name_wake, None, None)
            && let Some(h) =
                // SAFETY: `l.view` is a valid mapped ring block of `BLOCK_SIZE` bytes.
                unsafe {
                    RingHeader::from_raw(l.view, peerparty_protocol::frame_ring::BLOCK_SIZE)
                }
        {
            h.set_flag(peerparty_protocol::frame_ring::FLAG_HIDDEN, false);
        }
        // SAFETY: `ev_wake` is the live `pace_ev` handle joined before `CloseHandle`.
        unsafe { SetEvent(ev_wake as HANDLE) };
    });
    ready3.wait();
    let t4 = std::time::Instant::now();
    pace();
    unhide.join().unwrap();
    assert!(t4.elapsed().as_millis() < 200, "unhidden pane woke cleanly");
    assert_eq!(
        PACE.next_frame_us.load(Ordering::Acquire),
        0,
        "unhide cleared hidden throttle state"
    );

    // When Linux DMA-BUF capture is active, `vk_layer` owns pacing via futex so
    // `hook_video::capture::pace()` skips waiting while `pace_active()` stays true.
    with_ring(|h| {
        h.set_flag(FLAG_SYNC_WANTED, true);
        h.set_flag(peerparty_protocol::frame_ring::FLAG_DMABUF_ACTIVE, true);
    });
    assert!(pace_active());
    let t_dma = std::time::Instant::now();
    pace();
    assert!(
        t_dma.elapsed().as_millis() < 15,
        "dmabuf_active skips Wine-side double pacing"
    );
    with_ring(|h| h.set_flag(peerparty_protocol::frame_ring::FLAG_DMABUF_ACTIVE, false));

    configure(false, None, None);
    // SAFETY: All threads using `pace_ev` have been joined and it is owned by this test.
    unsafe { CloseHandle(pace_ev) };
}

#[test]
fn should_cloak_pane_requires_native_windows_live_pane_hwnd() {
    assert!(should_cloak_pane(false, true, true, 0x1234));
    assert!(
        !should_cloak_pane(true, true, true, 0x1234),
        "Wine never DWM-cloaks"
    );
    assert!(
        !should_cloak_pane(false, false, true, 0x1234),
        "solo mode never cloaks"
    );
    assert!(
        !should_cloak_pane(false, true, false, 0x1234),
        "inactive/fallback compositor uncloaks"
    );
    assert!(
        !should_cloak_pane(false, true, true, 0),
        "null hwnd never cloaks"
    );
}

#[test]
fn slot_wait_info_finds_lowest_pending_fence_and_reading_state() {
    let mut buf = [0u64; peerparty_protocol::frame_ring::BLOCK_SIZE / 8];
    // SAFETY: `buf` is 8-byte aligned and exactly `BLOCK_SIZE` bytes for `RingHeader`.
    let hdr = unsafe {
        RingHeader::from_raw(
            buf.as_mut_ptr().cast(),
            peerparty_protocol::frame_ring::BLOCK_SIZE,
        )
    }
    .unwrap();
    hdr.init();
    let ring_gen = 7u32;

    // Fresh ring: nothing pending, nothing reading.
    assert_eq!(
        slot_wait_info_in_ring(hdr, ring_gen, SLOTS, |_| true, 0),
        SlotWaitInfo {
            min_release_fence: None,
            has_reading_only: false
        }
    );

    // Two unreleased slots in the current generation + one from an older generation.
    hdr.released_gen[0].store(ring_gen - 1, Ordering::SeqCst);
    hdr.released[0].store(2, Ordering::SeqCst);
    hdr.released_gen[1].store(ring_gen, Ordering::SeqCst);
    hdr.released[1].store(9, Ordering::SeqCst);
    hdr.released_gen[2].store(ring_gen, Ordering::SeqCst);
    hdr.released[2].store(6, Ordering::SeqCst);
    assert_eq!(
        slot_wait_info_in_ring(hdr, ring_gen, SLOTS, |_| true, 4),
        SlotWaitInfo {
            min_release_fence: Some(6),
            has_reading_only: false
        }
    );

    // Excluding slot 2 selects slot 1's fence value (9); completed >= 9 yields None.
    assert_eq!(
        slot_wait_info_in_ring(hdr, ring_gen, SLOTS, |s| s != 2, 4),
        SlotWaitInfo {
            min_release_fence: Some(9),
            has_reading_only: false
        }
    );
    assert_eq!(
        slot_wait_info_in_ring(hdr, ring_gen, SLOTS, |_| true, 9),
        SlotWaitInfo {
            min_release_fence: None,
            has_reading_only: false
        }
    );

    // Slot 1 marked in `reading` while slot 2 has pending fence 6: reports both.
    hdr.reading
        .store((u64::from(ring_gen) << 32) | 1, Ordering::SeqCst);
    assert_eq!(
        slot_wait_info_in_ring(hdr, ring_gen, SLOTS, |_| true, 4),
        SlotWaitInfo {
            min_release_fence: Some(6),
            has_reading_only: true
        }
    );

    // 2-buffer pool (slots 0..2) with slot 0 excluded leaves only slot 1 (`reading`-only).
    assert_eq!(
        slot_wait_info_in_ring(hdr, ring_gen, 2, |s| s != 0, 4),
        SlotWaitInfo {
            min_release_fence: None,
            has_reading_only: true
        }
    );
}

#[test]
fn reset_clears_session_pacing_and_cloak_state() {
    let _turn = scoped_capture_test();
    let (_map, name) = session_ring();
    configure_as(true, Some(&name), None, None, true);
    let g = next_generation();
    send_surface(SurfaceMsg {
        generation: g,
        width: 16,
        height: 16,
        ..SurfaceMsg::default()
    });
    PACE.last_paced_present.store(42, Ordering::Release);
    PACE.next_frame_us.store(123_456, Ordering::Release);
    PACE.last_interval_us.store(16_667, Ordering::Release);
    CLOAK.set_for_test(0, true);
    let ep_before = epoch();

    reset();

    assert!(!enabled());
    assert!(!pixels());
    assert!(epoch() > ep_before, "reset bumps epoch");
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), 0);
    assert_eq!(STATE.atomics.current_at.load(Ordering::Acquire), 0);
    assert!(crate::sys::lock(&STATE.link).link.is_none());
    assert!(crate::sys::lock(&STATE.reported).is_empty());
    assert_eq!(PACE.last_paced_present.load(Ordering::Acquire), 0);
    assert_eq!(PACE.next_frame_us.load(Ordering::Acquire), 0);
    assert_eq!(PACE.last_interval_us.load(Ordering::Acquire), 0);
    assert_eq!(CLOAK.cloaked_hwnd(), 0);
    assert!(!CLOAK.logged());
    assert!(next_generation() > g, "generation stays monotonic");
}

#[test]
fn cloak_state_clear_only_clears_matching_hwnd() {
    let _turn = scoped_capture_test();
    CLOAK.set_for_test(0x1234, true);
    clear_cloak(0);
    assert_eq!(CLOAK.cloaked_hwnd(), 0x1234);
    clear_cloak(0x5678);
    assert_eq!(CLOAK.cloaked_hwnd(), 0x1234);
    clear_cloak(0x1234);
    assert_eq!(CLOAK.cloaked_hwnd(), 0);
    CLOAK.reset();
    assert!(!CLOAK.logged());
}

#[test]
fn frame_time_window_computes_stats_and_resets() {
    let mut win = FrameTimeWindow::new();
    // First timestamp only seeds `last_us`.
    assert!(win.record(1_000_000).is_none());
    // Steady 16 ms frames (62.5 FPS) flush once 250 ms elapses.
    let mut flushed = None;
    for i in 1..=20u64 {
        if let Some(stats) = win.record(1_000_000 + i * 16_000) {
            flushed = Some(stats);
            break;
        }
    }
    let (avg, p99, max, jitter) = flushed.expect("window flushed after ~250 ms");
    assert_eq!((avg, p99, max, jitter), (16_000, 16_000, 16_000, 0));

    // After reset, the first sample again only seeds `last_us`.
    win.reset();
    assert!(win.record(5_000_000).is_none());
    assert!(win.record(5_016_000).is_none());
}

#[test]
fn clear_surface_for_preserves_other_generations_and_take_over_reannounces_on_zero() {
    let _turn = scoped_capture_test();
    let g1 = next_generation();
    let g2 = next_generation();
    send_surface(SurfaceMsg {
        generation: g1,
        width: 320,
        height: 240,
        ..SurfaceMsg::default()
    });
    send_surface(SurfaceMsg {
        generation: g2,
        width: 640,
        height: 480,
        ..SurfaceMsg::default()
    });
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g2);

    // Destroying a non-active window's swap chain (g1) leaves active g2 untouched.
    clear_surface_for(&[g1]);
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g2);
    {
        let rep = crate::sys::lock(&STATE.reported);
        assert!(!rep.iter().any(|m| m.generation == g1));
        assert!(rep.iter().any(|m| m.generation == g2));
    }

    // Re-report g1 as active, then destroy g1: current drops to 0 while g2 remains in
    // `reported`, and g2's next `take_over` immediately re-announces g2 as current.
    send_surface(SurfaceMsg {
        generation: g1,
        width: 320,
        height: 240,
        ..SurfaceMsg::default()
    });
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g1);
    clear_surface_for(&[g1]);
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), 0);
    assert!(ring::take_over(g2));
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g2);
}

#[test]
fn announce_surface_guards_active_capture_against_smaller_secondary_swapchain() {
    let _turn = scoped_capture_test();
    let main_gen = next_generation();
    let small_gen = next_generation();

    ring::announce_surface(
        SurfaceMsg {
            generation: main_gen,
            width: 1920,
            height: 1080,
            ..SurfaceMsg::default()
        },
        None,
    );
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), main_gen);

    // A smaller secondary swap chain announcing while the primary swap chain is actively
    // presenting must not steal `current`, but must still be recorded for fallback takeover.
    ring::announce_surface(
        SurfaceMsg {
            generation: small_gen,
            width: 640,
            height: 360,
            ..SurfaceMsg::default()
        },
        None,
    );
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), main_gen);
    assert!(!ring::take_over(small_gen));
    assert!(
        crate::sys::lock(&STATE.reported)
            .iter()
            .any(|m| m.generation == small_gen)
    );

    // Once the primary swap chain goes quiet past TAKE_OVER_MS, the recorded secondary
    // swap chain can take over cleanly.
    std::thread::sleep(std::time::Duration::from_millis(TAKE_OVER_MS + 50));
    assert!(ring::take_over(small_gen));
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), small_gen);
}

#[test]
fn announce_surface_allows_same_swapchain_downward_resize_and_larger_takeover() {
    let _turn = scoped_capture_test();
    let g1 = next_generation();
    let g2 = next_generation();
    let g3 = next_generation();

    ring::announce_surface(
        SurfaceMsg {
            generation: g1,
            width: 1920,
            height: 1080,
            ..SurfaceMsg::default()
        },
        None,
    );
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g1);

    // Downward resize of the active swap chain itself (`replacing = Some(g1)`) takes over
    // immediately without waiting for TAKE_OVER_MS.
    ring::announce_surface(
        SurfaceMsg {
            generation: g2,
            width: 1280,
            height: 720,
            ..SurfaceMsg::default()
        },
        Some(g1),
    );
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g2);

    // A larger swap chain (e.g. main window replacing a smaller splash) takes over immediately.
    ring::announce_surface(
        SurfaceMsg {
            generation: g3,
            width: 2560,
            height: 1440,
            ..SurfaceMsg::default()
        },
        None,
    );
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g3);

    // A smaller secondary swap chain resizing itself (`replacing = Some(other_gen)` where
    // `other_gen != cur`) must still be deferred while `g3` is actively presenting.
    let secondary_old = next_generation();
    let secondary_new = next_generation();
    ring::announce_surface(
        SurfaceMsg {
            generation: secondary_new,
            width: 640,
            height: 360,
            ..SurfaceMsg::default()
        },
        Some(secondary_old),
    );
    assert_eq!(STATE.atomics.current.load(Ordering::Acquire), g3);
}
