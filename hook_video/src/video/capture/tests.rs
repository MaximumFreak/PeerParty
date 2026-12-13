use peerparty_base::sync::traced::Mutex;
use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{RingHeader, SLOTS};
use peerparty_protocol::ipc::SurfaceMsg;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::super::com::{
    self, Guid, IID_ID3D11DEVICE5, IID_ID3D11FENCE, IID_ID3D12COMMANDALLOCATOR,
    IID_ID3D12GRAPHICSCOMMANDLIST, IID_ID3D12RESOURCE, IID_IDXGIFACTORY1, query, release, vcall,
};
use super::cloak::{CLOAK, should_cloak_pane};
use super::d3d12::{Barrier, HeapProperties, STATE_COMMON, barrier};
use super::link::{open_link, open_ring, with_ring};
use super::pace::{PACE, pace_timeout_ms};
use super::ring::{FrameTimeWindow, TAKE_OVER_MS, slot_wait_info_in_ring};
use super::*;

fn warp() -> (usize, usize) {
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
    let create: Create =
        unsafe { std::mem::transmute(com::proc(m, c"D3D11CreateDevice").unwrap()) };
    let (mut device, mut ctx, mut fl) = (0usize, 0usize, 0u32);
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
    (device, ctx)
}

/// The tests that link to a ring block take turns (the link is one per process).
pub(crate) static SERIAL: Mutex<()> = Mutex::new("video.capture.serial", ());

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
    let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 4096) }.Value as *mut u8;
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
    let _turn = crate::sys::lock(&SERIAL);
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
    let _turn = crate::sys::lock(&SERIAL);
    let (_map, name) = session_ring();
    configure(true, Some(&name), None);
    assert!(enabled());
    let (device, ctx) = warp();
    let (w, h) = (32u32, 16u32);
    let desc = Texture2dDesc {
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
    let mut back = 0usize;
    assert!(
        vcall!(
            device,
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut back
        ) >= 0
    );
    let mut rtv = 0usize;
    assert!(
        vcall!(
            device,
            9,
            fn(usize, usize, *mut usize) -> i32,
            back,
            0,
            &mut rtv
        ) >= 0
    );
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv,
        [0.0f32, 1.0, 0.0, 1.0].as_ptr()
    );

    let mut cap = D3d11Capture::default();
    cap.capture(device, back, 0);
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
    let dev1 = query(other, &super::super::com::IID_ID3D11DEVICE1);
    let mut tex = 0usize;
    let hr = vcall!(
        dev1,
        48,
        fn(HANDLE, *const Guid, *mut usize) -> i32,
        ring.handles[p.slot],
        &super::super::com::IID_ID3D11TEXTURE2D,
        &mut tex
    );
    assert!(hr >= 0 && tex != 0, "OpenSharedResource1 {hr:#x}");
    let dev5 = query(other, &IID_ID3D11DEVICE5);
    let mut fence = 0usize;
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            ring.handles[SLOTS],
            &IID_ID3D11FENCE,
            &mut fence
        ) >= 0
    );
    let start = std::time::Instant::now();
    while vcall!(fence, 8, fn() -> u64) < p.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(
        vcall!(fence, 8, fn() -> u64) >= p.ready,
        "the content fence got there"
    );
    // Read through a typed copy (the shared texture is typeless).
    let typed_desc = Texture2dDesc { format: 87, ..desc };
    let mut plain = 0usize;
    assert!(
        vcall!(
            other,
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &typed_desc,
            0,
            &mut plain
        ) >= 0
    );
    vcall!(octx, 47, fn(usize, usize) -> (), plain, tex);
    let px = super::super::d3d11::read_pixels(other, octx, plain, w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x00ff00,
        "green arrived"
    );

    // The next frame goes to slot 1 (slot 0 is newest); with the compositor then
    // sampling slot 1, the one after goes to slot 2.
    cap.capture(device, back, 0);
    let p1 = with_ring(|r| r.published()).flatten().unwrap();
    assert_eq!(p1.slot, 1);
    with_ring(|r| r.take(p1.generation)).flatten().unwrap();
    cap.capture(device, back, 0);
    assert_eq!(with_ring(|r| r.published()).flatten().unwrap().slot, 2);

    // The same buffers again (a game resizing them without changing anything) keep
    // the set; a resize makes a new generation.
    assert_eq!(
        cap.ring.as_ref().unwrap().generation,
        p.generation,
        "the same set"
    );
    let small = Texture2dDesc {
        width: 8,
        height: 8,
        ..desc
    };
    let mut back2 = 0usize;
    assert!(
        vcall!(
            device,
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &small,
            0,
            &mut back2
        ) >= 0
    );
    cap.capture(device, back2, 0);

    let g2 = cap.ring.as_ref().unwrap().generation;
    assert!(g2 > p.generation);
    configure(false, None, None);
    drop(cap);
    for o in [
        fence, dev5, plain, tex, dev1, octx, other, rtv, back, back2, ctx, device,
    ] {
        release(o);
    }
}

/// Asked for pixels, a Direct3D 11 frame is read back through a staging texture,
/// without waiting, and lands in the pixel file a present or two later.
#[test]
fn d3d11_frames_are_read_back_into_pixels() {
    let _turn = crate::sys::lock(&SERIAL);
    let (ring, dir) = session_ring_file();
    configure_as(true, Some(&ring), None, None, true);
    assert!(pixels());
    assert!(pixel_dir().is_some_and(|d| !d.is_empty()));
    let (device, ctx) = warp();
    let (w, h) = (32u32, 16u32);
    let desc = Texture2dDesc {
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
    let mut back = 0usize;
    assert!(
        vcall!(
            device,
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut back
        ) >= 0
    );
    let mut rtv = 0usize;
    assert!(
        vcall!(
            device,
            9,
            fn(usize, usize, *mut usize) -> i32,
            back,
            0,
            &mut rtv
        ) >= 0
    );
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv,
        [1.0f32, 0.0, 0.0, 1.0].as_ptr()
    );
    let mut cap = D3d11Capture::default();
    let start = std::time::Instant::now();
    let p = loop {
        cap.capture(device, back, 0);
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
    for o in [rtv, back, ctx, device] {
        release(o);
    }
}

/// A Direct3D 12 frame (a texture cleared red on a WARP device's queue) goes into a
/// shared committed texture that a Direct3D 11 device opens, as the session does.
#[test]
fn d3d12_frames_reach_a_d3d11_device() {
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
    let _turn = crate::sys::lock(&SERIAL);
    let (_map, name) = session_ring();
    configure(true, Some(&name), None);
    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory = 0usize;
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);
    let f4 = query(factory, &IID_IDXGIFACTORY4);
    let mut adapter = 0usize;
    assert!(
        vcall!(
            f4,
            27,
            fn(*const Guid, *mut usize) -> i32,
            &IID_IDXGIADAPTER,
            &mut adapter
        ) >= 0,
        "EnumWarpAdapter"
    );
    let d3d12 = com::load("d3d12.dll");
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    let c12: Create12 =
        unsafe { std::mem::transmute(com::proc(d3d12, c"D3D12CreateDevice").unwrap()) };
    let mut dev = 0usize;
    assert!(
        unsafe {
            c12(
                adapter,
                0xb000,
                &super::super::com::IID_ID3D12DEVICE,
                &mut dev,
            )
        } >= 0
    );
    let mut queue = 0usize;
    assert!(
        vcall!(
            dev,
            8,
            fn(*const u32, *const Guid, *mut usize) -> i32,
            [0u32; 4].as_ptr(),
            &super::super::com::IID_ID3D12COMMANDQUEUE,
            &mut queue
        ) >= 0
    );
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
    let mut buffer = 0usize;
    let hr = vcall!(
        dev,
        27,
        fn(
            *const HeapProperties,
            u32,
            *const ResourceDesc,
            u32,
            usize,
            *const Guid,
            *mut usize,
        ) -> i32,
        &heap,
        0,
        &desc,
        0x4,
        0,
        &IID_ID3D12RESOURCE,
        &mut buffer
    );
    assert!(hr >= 0, "the game's buffer {hr:#x}");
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
    let mut handle = 0usize;
    vcall!(rtv_heap, 9, fn(*mut usize) -> *mut usize, &mut handle);
    vcall!(dev, 20, fn(usize, usize, usize) -> (), buffer, 0, handle);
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
    vcall!(
        list,
        48,
        fn(usize, *const f32, u32, usize) -> (),
        handle,
        [1.0f32, 0.0, 0.0, 1.0].as_ptr(),
        0,
        0
    );
    let to_present = barrier(buffer, 0x4, STATE_COMMON);
    vcall!(list, 26, fn(u32, *const Barrier) -> (), 1, &to_present);
    assert!(vcall!(list, 9, fn() -> i32) >= 0);
    vcall!(queue, 10, fn(u32, *const usize) -> (), 1, &list);

    let mut cap = D3d12Capture::new(dev, queue, w, h, typeless(87))
        .expect("shared Direct3D 12 textures on WARP");
    cap.capture(buffer);
    let p = with_ring(|r| r.published()).flatten().expect("published");
    assert_eq!((p.generation, p.slot, p.ready), (cap.generation, 0, 1));

    let (other, octx) = warp();
    let dev1 = query(other, &super::super::com::IID_ID3D11DEVICE1);
    let mut tex = 0usize;
    let hr = vcall!(
        dev1,
        48,
        fn(HANDLE, *const Guid, *mut usize) -> i32,
        cap.handles[p.slot],
        &super::super::com::IID_ID3D11TEXTURE2D,
        &mut tex
    );
    assert!(hr >= 0 && tex != 0, "OpenSharedResource1 {hr:#x}");
    let dev5 = query(other, &IID_ID3D11DEVICE5);
    let mut fence = 0usize;
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            cap.handles[SLOTS],
            &IID_ID3D11FENCE,
            &mut fence
        ) >= 0
    );
    let start = std::time::Instant::now();
    while vcall!(fence, 8, fn() -> u64) < p.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(vcall!(fence, 8, fn() -> u64) >= p.ready);
    let typed_desc = Texture2dDesc {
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
    let mut plain = 0usize;
    assert!(
        vcall!(
            other,
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &typed_desc,
            0,
            &mut plain
        ) >= 0
    );
    vcall!(octx, 47, fn(usize, usize) -> (), plain, tex);
    let px = super::super::d3d11::read_pixels(other, octx, plain, w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff0000,
        "red arrived"
    );
    configure(false, None, None);
    drop(cap);
    for o in [
        fence, dev5, plain, tex, dev1, octx, other, list, alloc, rtv_heap, buffer, queue, dev,
        adapter, f4, factory,
    ] {
        release(o);
    }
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
    let _turn = crate::sys::lock(&SERIAL);
    let (_map, ring_name) = session_ring();
    let pace_name = format!(r"Local\peerparty-pace-test-{}", std::process::id());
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
    let signaler = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(8));
        unsafe { SetEvent(ev_addr as HANDLE) };
    });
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
    let signaler2 = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(45));
        unsafe { SetEvent(ev_half as HANDLE) };
    });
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
    let unhide = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        if let Some(l) = open_link(&ring_name_wake, None, None)
            && let Some(h) =
                unsafe { RingHeader::from_raw(l.view, peerparty_protocol::frame_ring::BLOCK_SIZE) }
        {
            h.set_flag(peerparty_protocol::frame_ring::FLAG_HIDDEN, false);
        }
        unsafe { SetEvent(ev_wake as HANDLE) };
    });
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
    let _turn = crate::sys::lock(&SERIAL);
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
    let _turn = crate::sys::lock(&SERIAL);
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
