use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11Texture2D, Texture2dDesc,
};
use peerparty_base::com::dxgi::IDXGIResource1;

use super::display::*;
use super::render_loop::*;
use super::renderer::*;
use super::types::*;
use super::*;
use peerparty_base::sync::Mutex;
use peerparty_protocol::frame_ring::SLOTS;
use peerparty_protocol::ipc::SurfaceMsg;
use peerparty_protocol::session::PaneRect;
use std::sync::atomic::{AtomicBool, AtomicU32};

mod color_tests;
mod swap_tests;
mod sync_tests;

/// A pane's frames as shown: new ones, one shown twice, one never shown, and the
/// line once the time is up (the counts start again after it).
#[test]
fn a_panes_frames_are_counted_as_shown() {
    let t0 = std::time::Instant::now();
    let mut s = Shown::default();
    assert!(s.report(t0).is_none(), "starts the clock");
    for seq in [1, 2, 2, 4, 5] {
        s.presented(Some(seq));
    }
    s.presented(None);
    assert_eq!((s.new, s.again, s.missed, s.presents), (4, 1, 1, 6));
    assert!(s.report(t0 + std::time::Duration::from_secs(5)).is_none());
    let line = s.report(t0 + SHOWN_EVERY).unwrap();
    assert!(line.starts_with("4 new frames shown"), "{line}");
    assert!(
        line.contains("1 shown again") && line.contains("1 it made never shown"),
        "{line}"
    );
    assert_eq!(
        (s.new, s.again, s.missed, s.presents, s.last),
        (0, 0, 0, 0, Some(5))
    );
    s.presented(Some(2));
    assert_eq!(
        s.missed, 0,
        "back to 2 after 5: a ring set up again, nothing missed"
    );
    s.last = Some(0xff_ffff);
    s.presented(Some(0));
    assert_eq!(s.missed, 0, "0 follows 0xffffff");
    s.presented(Some(3));
    assert_eq!(s.missed, 2);
}

fn create_warp_device() -> (ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>) {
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
    // SAFETY: `D3D11CreateDevice` in `d3d11.dll` matches the `Create` signature.
    let create: Create =
        unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    assert!(
        // SAFETY: Valid WARP `D3D11CreateDevice` call with valid out-pointers.
        unsafe {
            create(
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
    (
        // SAFETY: `D3D11CreateDevice` returned a non-null owned `ID3D11Device`.
        unsafe { ComPtr::<ID3D11Device>::from_raw(dev) }.expect("WARP device"),
        // SAFETY: `D3D11CreateDevice` returned a non-null owned `ID3D11DeviceContext`.
        unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx) }.expect("WARP context"),
    )
}

fn surface_again(m: &SurfaceMsg) -> SharedSurface {
    SharedSurface::duplicate(m).expect("handles duplicated")
}

/// `tex`'s pixels (BGRA, w x h), through a staging copy.
fn read(r: &Renderer, tex: &ComPtr<ID3D11Texture2D>, w: u32, h: u32) -> Vec<u32> {
    let desc = Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: 87,
        sample_count: 1,
        sample_quality: 0,
        usage: 3,
        bind_flags: 0,
        cpu_access: 0x20000,
        misc: 0,
    };
    let staging = r.dev.create_texture_2d(&desc, None).expect("staging");
    r.ctx.copy_resource(&staging, tex);
    let mapped = r.ctx.map(&staging, 0, 1, 0).expect("map staging");
    let pitch = mapped.row_pitch as usize;
    let mut out = Vec::new();
    for y in 0..h as usize {
        // SAFETY: `mapped.data` is valid for `h` rows of `pitch` bytes; each row holds `w` u32 BGRA pixels.
        out.extend_from_slice(unsafe {
            std::slice::from_raw_parts(mapped.data.add(y * pitch) as *const u32, w as usize)
        });
    }
    r.ctx.unmap(&staging, 0);
    out
}

/// The whole way round on WARP, in this process: a "copy" (a device of its own) puts a
/// frame in a shared texture and publishes it; the window's thread opens the textures
/// on a device of its own on the same adapter, draws the frame, presents, and signals
/// the release fence, which the copy's device sees completed.
#[test]
fn a_published_frame_is_drawn_and_released() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    // SAFETY: Creating a temporary hidden popup test window using the built-in STATIC class.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            128,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null());

    // The copy's side: WARP, three shared textures (the first cleared red) and two fences.
    let (dev, ctx) = create_warp_device();
    let dev5 = dev.query::<ID3D11Device5>().expect("ID3D11Device5");
    let ctx4 = ctx
        .query::<ID3D11DeviceContext4>()
        .expect("ID3D11DeviceContext4");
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
        bind_flags: 0x28,
        cpu_access: 0,
        misc: 0x802,
    };
    let mut textures = Vec::new();
    let mut handles = Vec::new();
    for _ in 0..SLOTS {
        let t = dev.create_texture_2d(&desc, None).expect("shared texture");
        let r1 = t.query::<IDXGIResource1>().expect("IDXGIResource1");
        let hnd = r1
            .create_shared_handle(0x8000_0001)
            .expect("shared tex handle");
        textures.push(t);
        handles.push(hnd as usize as u64);
    }
    let rtv = dev
        .create_render_target_view(&textures[0])
        .expect("slot 0 RTV");
    ctx.clear_render_target_view(&rtv, &[1.0, 0.0, 0.0, 1.0]);
    let fences = [
        dev5.create_fence(0, 0x2).expect("content fence"),
        dev5.create_fence(0, 0x2).expect("release fence"),
    ];
    let fence_handles = [
        fences[0]
            .create_shared_handle(0x1000_0000)
            .expect("content fence handle") as usize as u64,
        fences[1]
            .create_shared_handle(0x1000_0000)
            .expect("release fence handle") as usize as u64,
    ];
    ctx4.signal(&fences[0], 1);
    ctx.flush();
    let ring = RingBlock::create(std::process::id()).expect("a ring block");
    ring.header().publish(1, 0, 1);

    // The session's side.
    let m = SurfaceMsg {
        pid: std::process::id(),
        generation: 1,
        textures: handles,
        content: fence_handles[0],
        release: fence_handles[1],
        width: w,
        height: h,
        format: 87,
        api: "d3d11".into(),
        color_space: 0,
        pixels: None,
        stride: 0,
    };
    let surface = Arc::new(SharedSurface::duplicate(&m).expect("handles duplicated"));
    // Test window isn't shown on an interactive desktop (and may run on an isolated
    // non-input desktop where Present returns DXGI_STATUS_OCCLUDED).
    let gpu = Gpu::start_for_test(hwnd).expect("the drawing thread");
    gpu.set(vec![PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 128,
            height: 64,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 128,
            height: 64,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: true,
        ring: Some(ring.clone()),
        surface: Some(surface),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    }]);
    let start = std::time::Instant::now();
    while !(gpu.live(0) && ring.header().presents.load(Ordering::SeqCst) > 0) {
        assert!(start.elapsed().as_secs() < 10, "drawn within 10 s");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        1 << 32,
        "it samples slot 0 of set 1"
    );
    let released = ring.header().released[0].load(Ordering::SeqCst);
    assert!(released > 0, "slot 0's release noted");
    while fences[1].completed_value() < released {
        assert!(
            start.elapsed().as_secs() < 10,
            "the copy's device sees the release"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The copy may now write any slot but the one being sampled.
    assert_eq!(ring.header().pick(1, |v| v <= released), Some(1));

    // A new frame in slot 1 wakes the thread through the frame event.
    ring.header().publish(1, 1, 1);
    // SAFETY: `gpu.event_name` is a NUL-terminated UTF-16 event name created by `Gpu::start_for_test`.
    let event = unsafe {
        windows_sys::Win32::System::Threading::OpenEventW(0x2, 0, wide(&gpu.event_name).as_ptr())
    };
    assert!(!event.is_null(), "the hooks can open the frame event");
    // SAFETY: `event` is a valid non-null event handle opened with `EVENT_MODIFY_STATE`.
    unsafe { SetEvent(event) };
    while ring.header().reading.load(Ordering::SeqCst) != (1 << 32 | 1) {
        assert!(start.elapsed().as_secs() < 10, "slot 1 taken");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    drop(gpu);
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE,
        "it lets go when it stops"
    );

    // What it draws: the frame scaled into its pane, black around it.
    let mut r =
        Renderer::new(hwnd, luid_of(surface_again(&m).textures[0]).unwrap()).expect("a renderer");
    // Drawn for an SDR display, whatever this PC's is.
    r.display = Display::SDR;
    let s2 = Arc::new(surface_again(&m));
    let mut pane = Pane::default();
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 32,
            y: 16,
            width: 64,
            height: 32,
        },
        pane: PaneRect {
            x: 32,
            y: 16,
            width: 64,
            height: 32,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: true,
        ring: None,
        surface: Some(s2.clone()),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    };
    pane.opened = r.open(&s2);
    assert!(
        pane.opened.is_some(),
        "the textures open on the window's device"
    );
    let target_desc = Texture2dDesc {
        width: 128,
        height: 64,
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
    let target = r.dev.create_texture_2d(&target_desc, None).expect("target");
    let trtv = r.dev.create_render_target_view(&target).expect("trtv");
    assert_eq!(
        r.draw(&trtv, std::slice::from_mut(&mut pane), &[Some((0, 1))]),
        vec![(0, 0)]
    );
    let px = read(&r, &target, 128, 64);
    assert_eq!(
        px[40 * 128 + 64] & 0x00ff_ffff,
        0xff0000,
        "red inside the pane"
    );
    assert_eq!(px[8 * 128 + 8] & 0x00ff_ffff, 0, "black outside it");
    assert_eq!(px[16 * 128 + 31] & 0x00ff_ffff, 0, "just left of it");
    assert_eq!(
        px[16 * 128 + 32] & 0x00ff_ffff,
        0xff0000,
        "its top-left pixel"
    );
    drop(pane);
    drop(trtv);
    drop(target);
    drop(r);
    // SAFETY: Closes the test event handle and destroys the temporary test window once.
    unsafe {
        CloseHandle(event);
        DestroyWindow(hwnd);
    }
    drop((textures, fences, rtv, ctx4, dev5, ctx, dev));
}

/// PQ's inverse EOTF: nits to a code value.
fn pq(nits: f32) -> f32 {
    let y = (nits / 10000.0).powf(0.159_301_76);
    ((0.835_937_5 + 18.851_563 * y) / (1.0 + 18.6875 * y)).powf(78.84375)
}

fn half(h: u16) -> f32 {
    let (s, e, m) = (
        (h >> 15) & 1,
        i32::from((h >> 10) & 0x1f),
        f32::from(h & 0x3ff),
    );
    let v = match e {
        0 => m * 2f32.powi(-24),
        31 => f32::INFINITY,
        e => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    };
    if s == 1 { -v } else { v }
}

/// One pixel of `tex` (an R16G16B16A16_FLOAT texture, `w x h`).
fn read_float(
    r: &Renderer,
    tex: &ComPtr<ID3D11Texture2D>,
    w: u32,
    h: u32,
    x: u32,
    y: u32,
) -> [f32; 4] {
    let desc = Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: 10,
        sample_count: 1,
        sample_quality: 0,
        usage: 3,
        bind_flags: 0,
        cpu_access: 0x20000,
        misc: 0,
    };
    let staging = r.dev.create_texture_2d(&desc, None).expect("staging");
    r.ctx.copy_resource(&staging, tex);
    let mapped = r.ctx.map(&staging, 0, 1, 0).expect("map staging");
    let pitch = mapped.row_pitch as usize;
    // SAFETY: `mapped.data` is valid for `h` rows of `pitch` bytes; `(x, y)` is within `w x h` of 8-byte RGBA16F pixels.
    let p = unsafe {
        std::slice::from_raw_parts(
            mapped.data.add(y as usize * pitch + x as usize * 8) as *const u16,
            4,
        )
    };
    let out = [half(p[0]), half(p[1]), half(p[2]), half(p[3])];
    r.ctx.unmap(&staging, 0);
    out
}

struct SharedTestObjects {
    _textures: Vec<ComPtr<ID3D11Texture2D>>,
    fences: [ComPtr<ID3D11Fence>; 2],
}

/// A "copy's" set of shared textures in `format`, each cleared to `color`, and its
/// fences, on WARP device `dev`: what a hook reports.
fn shared_set(
    dev: &ComPtr<ID3D11Device>,
    ctx: &ComPtr<ID3D11DeviceContext>,
    format: u32,
    color: [f32; 4],
    color_space: u32,
) -> (SurfaceMsg, SharedTestObjects) {
    let dev5 = dev.query::<ID3D11Device5>().expect("ID3D11Device5");
    let (w, h) = (16u32, 16u32);
    let desc = Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: 0x28,
        cpu_access: 0,
        misc: 0x802,
    };
    let (mut textures, mut handles) = (Vec::new(), Vec::new());
    for _ in 0..SLOTS {
        let t = dev
            .create_texture_2d(&desc, None)
            .unwrap_or_else(|hr| panic!("a shared texture in format {format}: {hr:#x}"));
        let rtv = dev.create_render_target_view(&t).expect("shared RTV");
        ctx.clear_render_target_view(&rtv, &color);
        let r1 = t.query::<IDXGIResource1>().expect("IDXGIResource1");
        let hnd = r1.create_shared_handle(0x8000_0001).expect("shared handle");
        textures.push(t);
        handles.push(hnd as usize as u64);
    }
    let fences = [
        dev5.create_fence(0, 0x2).expect("content fence"),
        dev5.create_fence(0, 0x2).expect("release fence"),
    ];
    let fence_handles = [
        fences[0]
            .create_shared_handle(0x1000_0000)
            .expect("content fence handle") as usize as u64,
        fences[1]
            .create_shared_handle(0x1000_0000)
            .expect("release fence handle") as usize as u64,
    ];
    ctx.flush();
    let m = SurfaceMsg {
        pid: std::process::id(),
        generation: 1,
        textures: handles,
        content: fence_handles[0],
        release: fence_handles[1],
        width: w,
        height: h,
        format,
        api: "d3d11".into(),
        color_space,
        pixels: None,
        stride: 0,
    };
    (
        m,
        SharedTestObjects {
            _textures: textures,
            fences,
        },
    )
}

/// Pane `set` of `sets` drawn into a new 16x16 target in `format` for `display`.
fn draw_for(
    r: &mut Renderer,
    sets: &[(SurfaceMsg, SharedTestObjects)],
    format: u32,
    display: Display,
    set: usize,
) -> ComPtr<ID3D11Texture2D> {
    r.display = display;
    r.params = None;
    let s = Arc::new(surface_again(&sets[set].0));
    let mut pane = Pane::default();
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: None,
        surface: Some(s.clone()),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    };
    pane.opened = r.open(&s);
    assert!(pane.opened.is_some(), "set {set} opens");
    let desc = Texture2dDesc {
        width: 16,
        height: 16,
        mip_levels: 1,
        array_size: 1,
        format,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: 0x20,
        cpu_access: 0,
        misc: 0,
    };
    let t = r.dev.create_texture_2d(&desc, None).expect("target tex");
    let rtv = r.dev.create_render_target_view(&t).expect("target rtv");
    assert_eq!(
        r.draw(&rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))])
            .len(),
        1
    );
    t
}

fn near(got: f32, want: f32, what: &str) {
    assert!(
        (got - want).abs() <= want.abs() * 0.02 + 0.005,
        "{what}: {got}, not {want}"
    );
}
