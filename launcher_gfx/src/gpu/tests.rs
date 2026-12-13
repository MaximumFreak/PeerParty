use super::display::*;
use super::render_loop::*;
use super::renderer::*;
use super::*;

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

/// D3D11_TEXTURE2D_DESC.
#[repr(C)]
struct TexDesc {
    width: u32,
    height: u32,
    mips: u32,
    array: u32,
    format: u32,
    samples: u32,
    quality: u32,
    usage: u32,
    bind: u32,
    cpu: u32,
    misc: u32,
}

fn surface_again(m: &SurfaceMsg) -> SharedSurface {
    SharedSurface::duplicate(m).expect("handles duplicated")
}

/// `tex`'s pixels (BGRA, w x h), through a staging copy.
fn read(r: &Renderer, tex: usize, w: u32, h: u32) -> Vec<u32> {
    let desc = TexDesc {
        width: w,
        height: h,
        mips: 1,
        array: 1,
        format: 87,
        samples: 1,
        quality: 0,
        usage: 3,
        bind: 0,
        cpu: 0x20000,
        misc: 0,
    };
    let mut staging = 0usize;
    assert!(
        vcall!(
            r.dev,
            5,
            fn(*const TexDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut staging
        ) >= 0
    );
    vcall!(r.ctx, 47, fn(usize, usize) -> (), staging, tex);
    let mut mapped = [0usize; 2];
    assert!(
        vcall!(
            r.ctx,
            14,
            fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
            staging,
            0,
            1,
            0,
            &mut mapped
        ) >= 0
    );
    let pitch = mapped[1] & 0xffff_ffff;
    let mut out = Vec::new();
    for y in 0..h as usize {
        out.extend_from_slice(unsafe {
            std::slice::from_raw_parts((mapped[0] + y * pitch) as *const u32, w as usize)
        });
    }
    vcall!(r.ctx, 15, fn(usize, u32) -> (), staging, 0);
    release(staging);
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
        unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    assert!(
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
    let dev5 = query(dev, &IID_ID3D11DEVICE5);
    let ctx4 = query(ctx, &IID_ID3D11DEVICECONTEXT4);
    const IID_IDXGIRESOURCE1: Guid = Guid(
        0x30961379,
        0x4609,
        0x4a41,
        [0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1],
    );
    let (w, h) = (32u32, 16u32);
    let desc = TexDesc {
        width: w,
        height: h,
        mips: 1,
        array: 1,
        format: 87,
        samples: 1,
        quality: 0,
        usage: 0,
        bind: 0x28,
        cpu: 0,
        misc: 0x802,
    };
    let mut textures = Vec::new();
    let mut handles = Vec::new();
    for _ in 0..SLOTS {
        let mut t = 0usize;
        assert!(
            vcall!(
                dev,
                5,
                fn(*const TexDesc, usize, *mut usize) -> i32,
                &desc,
                0,
                &mut t
            ) >= 0
        );
        let r1 = query(t, &IID_IDXGIRESOURCE1);
        let mut hnd: HANDLE = std::ptr::null_mut();
        assert!(
            vcall!(
                r1,
                13,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                0x8000_0001,
                0,
                &mut hnd
            ) >= 0
        );
        release(r1);
        textures.push(t);
        handles.push(hnd as usize as u64);
    }
    let mut rtv = 0usize;
    assert!(
        vcall!(
            dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            textures[0],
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
    let mut fences = [0usize; 2];
    let mut fence_handles = [0u64; 2];
    for i in 0..2 {
        assert!(
            vcall!(
                dev5,
                68,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                0x2,
                &IID_ID3D11FENCE,
                &mut fences[i]
            ) >= 0
        );
        let mut hnd: HANDLE = std::ptr::null_mut();
        assert!(
            vcall!(
                fences[i],
                7,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                0x1000_0000,
                0,
                &mut hnd
            ) >= 0
        );
        fence_handles[i] = hnd as usize as u64;
    }
    vcall!(ctx4, 147, fn(usize, u64) -> i32, fences[0], 1);
    vcall!(ctx, 111, fn() -> ());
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
    while vcall!(fences[1], 8, fn() -> u64) < released {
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
    let event = unsafe {
        windows_sys::Win32::System::Threading::OpenEventW(0x2, 0, wide(&gpu.event_name).as_ptr())
    };
    assert!(!event.is_null(), "the hooks can open the frame event");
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
    let target_desc = TexDesc {
        width: 128,
        height: 64,
        mips: 1,
        array: 1,
        format: 87,
        samples: 1,
        quality: 0,
        usage: 0,
        bind: 0x20,
        cpu: 0,
        misc: 0,
    };
    let mut target = 0usize;
    assert!(
        vcall!(
            r.dev,
            5,
            fn(*const TexDesc, usize, *mut usize) -> i32,
            &target_desc,
            0,
            &mut target
        ) >= 0
    );
    let mut trtv = 0usize;
    assert!(
        vcall!(
            r.dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            target,
            0,
            &mut trtv
        ) >= 0
    );
    assert_eq!(
        r.draw(trtv, std::slice::from_mut(&mut pane), &[Some((0, 1))]),
        vec![(0, 0)]
    );
    let px = read(&r, target, 128, 64);
    assert_eq!(
        px[40 * 128 / 2 + 64] & 0x00ff_ffff,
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
    for o in [trtv, target] {
        release(o);
    }
    drop(r);
    unsafe {
        CloseHandle(event);
        DestroyWindow(hwnd);
    }
    for o in textures
        .into_iter()
        .chain(fences)
        .chain([rtv, ctx4, dev5, ctx, dev])
    {
        release(o);
    }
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
fn read_float(r: &Renderer, tex: usize, w: u32, h: u32, x: u32, y: u32) -> [f32; 4] {
    let desc = TexDesc {
        width: w,
        height: h,
        mips: 1,
        array: 1,
        format: 10,
        samples: 1,
        quality: 0,
        usage: 3,
        bind: 0,
        cpu: 0x20000,
        misc: 0,
    };
    let mut staging = 0usize;
    assert!(
        vcall!(
            r.dev,
            5,
            fn(*const TexDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut staging
        ) >= 0
    );
    vcall!(r.ctx, 47, fn(usize, usize) -> (), staging, tex);
    let mut mapped = [0usize; 2];
    assert!(
        vcall!(
            r.ctx,
            14,
            fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
            staging,
            0,
            1,
            0,
            &mut mapped
        ) >= 0
    );
    let pitch = mapped[1] & 0xffff_ffff;
    let p = unsafe {
        std::slice::from_raw_parts(
            (mapped[0] + y as usize * pitch + x as usize * 8) as *const u16,
            4,
        )
    };
    let out = [half(p[0]), half(p[1]), half(p[2]), half(p[3])];
    vcall!(r.ctx, 15, fn(usize, u32) -> (), staging, 0);
    release(staging);
    out
}

/// A "copy's" set of shared textures in `format`, each cleared to `color`, and its
/// fences, on WARP device `dev`: what a hook reports.
fn shared_set(
    dev: usize,
    ctx: usize,
    format: u32,
    color: [f32; 4],
    color_space: u32,
) -> (SurfaceMsg, Vec<usize>) {
    const IID_IDXGIRESOURCE1: Guid = Guid(
        0x30961379,
        0x4609,
        0x4a41,
        [0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1],
    );
    let dev5 = query(dev, &IID_ID3D11DEVICE5);
    let (w, h) = (16u32, 16u32);
    let desc = TexDesc {
        width: w,
        height: h,
        mips: 1,
        array: 1,
        format,
        samples: 1,
        quality: 0,
        usage: 0,
        bind: 0x28,
        cpu: 0,
        misc: 0x802,
    };
    let (mut objects, mut handles) = (Vec::new(), Vec::new());
    for _ in 0..SLOTS {
        let mut t = 0usize;
        assert!(
            vcall!(
                dev,
                5,
                fn(*const TexDesc, usize, *mut usize) -> i32,
                &desc,
                0,
                &mut t
            ) >= 0,
            "a shared texture in format {format}"
        );
        let mut rtv = 0usize;
        assert!(vcall!(dev, 9, fn(usize, usize, *mut usize) -> i32, t, 0, &mut rtv) >= 0);
        vcall!(ctx, 50, fn(usize, *const f32) -> (), rtv, color.as_ptr());
        release(rtv);
        let r1 = query(t, &IID_IDXGIRESOURCE1);
        let mut hnd: HANDLE = std::ptr::null_mut();
        assert!(
            vcall!(
                r1,
                13,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                0x8000_0001,
                0,
                &mut hnd
            ) >= 0
        );
        release(r1);
        objects.push(t);
        handles.push(hnd as usize as u64);
    }
    let mut fence_handles = [0u64; 2];
    for fh in &mut fence_handles {
        let mut f = 0usize;
        assert!(
            vcall!(
                dev5,
                68,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                0x2,
                &IID_ID3D11FENCE,
                &mut f
            ) >= 0
        );
        let mut hnd: HANDLE = std::ptr::null_mut();
        assert!(
            vcall!(
                f,
                7,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                0x1000_0000,
                0,
                &mut hnd
            ) >= 0
        );
        *fh = hnd as usize as u64;
        objects.push(f);
    }
    release(dev5);
    vcall!(ctx, 111, fn() -> ());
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
    (m, objects)
}

/// Pane `set` of `sets` drawn into a new 16x16 target in `format` for `display`.
fn draw_for(
    r: &mut Renderer,
    sets: &[(SurfaceMsg, Vec<usize>)],
    format: u32,
    display: Display,
    set: usize,
) -> usize {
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
    let desc = TexDesc {
        width: 16,
        height: 16,
        mips: 1,
        array: 1,
        format,
        samples: 1,
        quality: 0,
        usage: 0,
        bind: 0x20,
        cpu: 0,
        misc: 0,
    };
    let mut t = 0usize;
    assert!(
        vcall!(
            r.dev,
            5,
            fn(*const TexDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut t
        ) >= 0
    );
    let mut rtv = 0usize;
    assert!(
        vcall!(
            r.dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            t,
            0,
            &mut rtv
        ) >= 0
    );
    assert_eq!(
        r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))])
            .len(),
        1
    );
    release(rtv);
    t
}

fn near(got: f32, want: f32, what: &str) {
    assert!(
        (got - want).abs() <= want.abs() * 0.02 + 0.005,
        "{what}: {got}, not {want}"
    );
}

/// Each kind of frame drawn for each kind of display, on WARP: an HDR10 frame decoded
/// from PQ to scRGB nits (its BT.2020 red going out of BT.709's gamut, kept) or
/// tone-mapped to sRGB, an SDR frame at Windows' SDR white or as it is, and a float
/// (scRGB) frame as it is.
#[test]
fn hdr10_and_sdr_frames_on_hdr_and_sdr_displays() {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            16,
            16,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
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
        unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    assert!(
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

    let grey100 = pq(100.0);
    let sets = [
        shared_set(
            dev,
            ctx,
            24,
            [grey100, grey100, grey100, 1.0],
            COLOR_SPACE_HDR10,
        ),
        shared_set(dev, ctx, 24, [grey100, 0.0, 0.0, 1.0], COLOR_SPACE_HDR10),
        shared_set(
            dev,
            ctx,
            24,
            [pq(203.0), pq(203.0), pq(203.0), 1.0],
            COLOR_SPACE_HDR10,
        ),
        shared_set(dev, ctx, 87, [0.5, 0.5, 0.5, 1.0], COLOR_SPACE_SRGB),
        shared_set(dev, ctx, 10, [2.5, 2.5, 2.5, 1.0], COLOR_SPACE_SCRGB),
    ];
    let mut r = Renderer::new(
        hwnd,
        luid_of(surface_again(&sets[0].0).textures[0]).unwrap(),
    )
    .expect("a renderer");
    let hdr = Display {
        hdr: true,
        sdr_white: 2.5,
        refresh_hz: 60,
    };

    // An HDR display (scRGB, 1.0 = 80 nits).
    let t = draw_for(&mut r, &sets, 10, hdr, 0);
    let p = read_float(&r, t, 16, 16, 8, 8);
    for c in &p[..3] {
        near(*c, 100.0 / 80.0, "100-nit grey");
    }
    release(t);
    let t = draw_for(&mut r, &sets, 10, hdr, 1);
    let p = read_float(&r, t, 16, 16, 8, 8);
    near(p[0], 1.660_491 * 100.0 / 80.0, "BT.2020 red's red");
    near(
        p[1],
        -0.124_55 * 100.0 / 80.0,
        "BT.2020 red's green, out of gamut",
    );
    release(t);
    let t = draw_for(&mut r, &sets, 10, hdr, 3);
    near(
        read_float(&r, t, 16, 16, 8, 8)[1],
        0.215_86 * 2.5,
        "SDR grey at SDR white",
    );
    release(t);
    let t = draw_for(&mut r, &sets, 10, hdr, 4);
    near(read_float(&r, t, 16, 16, 8, 8)[2], 2.5, "scRGB as it is");
    release(t);

    // An SDR display (sRGB-encoded BGRA).
    let px = |r: &Renderer, t: usize| read(r, t, 16, 16)[8 * 16 + 8];
    let t = draw_for(&mut r, &sets, 87, Display::SDR, 2);
    let g = (px(&r, t) >> 8) & 0xff;
    assert!(
        (242..=245).contains(&g),
        "203-nit grey rolled off just under white: {g}"
    );
    release(t);
    let t = draw_for(&mut r, &sets, 87, Display::SDR, 3);
    assert_eq!(px(&r, t) & 0x00ff_ffff, 0x80_8080, "SDR as it is");
    release(t);
    let t = draw_for(&mut r, &sets, 87, Display::SDR, 0);
    let g = (px(&r, t) >> 8) & 0xff;
    assert!(
        (183..=189).contains(&g),
        "100-nit grey, under the knee: {g}"
    );
    release(t);

    drop(r);
    for (_, objects) in sets {
        for o in objects {
            release(o);
        }
    }
    release(ctx);
    release(dev);
    unsafe { DestroyWindow(hwnd) };
}

/// Frames as pixels (`PEERPARTY_COMPOSITOR=pixels`, a Linux session's way): a pixel
/// file as a hook writes one, its slot uploaded into the pane's texture and drawn, on
/// the first adapter's device.
#[test]
fn a_pixel_file_pane_is_uploaded_and_drawn() {
    use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let dir = std::env::temp_dir().join(format!("peerparty-gpu-pixels-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (16u32, 16u32);
    let stride = w * 4;
    let mut bytes = vec![0u8; pixels_size(stride, h).unwrap()];
    let s1 = slot_bytes(stride, h).unwrap();
    for px in bytes[s1..s1 + (stride * h) as usize].chunks_mut(4) {
        px.copy_from_slice(&[0, 0, 0xff, 0xff]); // BGRA red
    }
    let path = dir.join("pixels-7-1");
    std::fs::write(&path, &bytes).unwrap();
    let m = SurfaceMsg {
        pid: 7,
        generation: 1,
        textures: Vec::new(),
        content: 0,
        release: 0,
        width: w,
        height: h,
        format: 87,
        api: "vulkan".into(),
        color_space: 0,
        pixels: Some(path.to_string_lossy().into_owned()),
        stride,
    };
    let s = Arc::new(SharedSurface::duplicate(&m).expect("the pixel file maps"));
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            16,
            16,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    let mut r = Renderer::new(hwnd, default_luid().expect("an adapter")).expect("a renderer");
    r.display = Display::SDR;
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
    let o = pane.opened.as_mut().expect("its texture");
    assert!(o.pixels);
    r.upload(o, 1, 5);
    assert_eq!(o.uploaded, Some((1, 5)));
    let desc = TexDesc {
        width: 16,
        height: 16,
        mips: 1,
        array: 1,
        format: 87,
        samples: 1,
        quality: 0,
        usage: 0,
        bind: 0x20,
        cpu: 0,
        misc: 0,
    };
    let mut t = 0usize;
    assert!(
        vcall!(
            r.dev,
            5,
            fn(*const TexDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut t
        ) >= 0
    );
    let mut rtv = 0usize;
    assert!(
        vcall!(
            r.dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            t,
            0,
            &mut rtv
        ) >= 0
    );
    // Simulate an injected OSD (such as RTSS) leaving scissor + cull + zero write mask
    // dirty on the D3D11 context before `draw`: `draw` must rebind its own state.
    let mut bad_blend_desc = [0u32; 2 + 8 * 8];
    bad_blend_desc[9] = 0; // RenderTargetWriteMask = 0 (blocks all writes)
    let bad_raster_desc: [u32; 10] = [3, 3, 0, 0, 0, 0, 1, 1, 0, 0]; // CULL_BACK + ScissorEnable = TRUE
    let (mut bad_blend, mut bad_raster) = (0usize, 0usize);
    assert!(
        vcall!(
            r.dev,
            20,
            fn(*const u32, *mut usize) -> i32,
            bad_blend_desc.as_ptr(),
            &mut bad_blend
        ) >= 0
    );
    assert!(
        vcall!(
            r.dev,
            22,
            fn(*const u32, *mut usize) -> i32,
            bad_raster_desc.as_ptr(),
            &mut bad_raster
        ) >= 0
    );
    let empty_scissor = [0i32; 4];
    vcall!(
        r.ctx,
        35,
        fn(usize, *const f32, u32) -> (),
        bad_blend,
        [0f32; 4].as_ptr(),
        0
    );
    vcall!(r.ctx, 43, fn(usize) -> (), bad_raster);
    vcall!(r.ctx, 45, fn(u32, *const [i32; 4]) -> (), 1, &empty_scissor);

    assert_eq!(
        r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((1, 0))]),
        vec![(0, 1)]
    );
    assert_eq!(
        read(&r, t, 16, 16)[8 * 16 + 8] & 0x00ff_ffff,
        0xff0000,
        "red from slot 1 even after dirty D3D11 state"
    );
    release(bad_raster);
    release(bad_blend);
    release(rtv);
    release(t);
    drop(pane);
    drop(r);
    drop(s);
    unsafe { DestroyWindow(hwnd) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inputs_follow_colour_space_and_format() {
    assert_eq!(input_of(24, 12), 2);
    assert_eq!(input_of(24, 0), 0);
    assert_eq!(input_of(10, 0), 1, "float frames are linear light");
    assert_eq!(input_of(87, 10), 1);
    assert_eq!(input_of(87, 0), 0);
    assert_eq!(
        input_of(29, 0),
        3,
        "typed R8G8B8A8_UNORM_SRGB SRV is hardware-decoded to linear SDR"
    );
    assert_eq!(
        input_of(91, 0),
        3,
        "typed B8G8R8A8_UNORM_SRGB SRV is hardware-decoded to linear SDR"
    );
    assert_eq!(
        input_of(93, 0),
        3,
        "typed B8G8R8X8_UNORM_SRGB SRV is hardware-decoded to linear SDR"
    );
    // Typeless shared textures still map to UNORM (input 0), while typed _SRGB keeps _SRGB for SRV creation.
    assert_eq!(
        (
            shared_srv_format(27),
            shared_srv_format(90),
            shared_srv_format(92)
        ),
        (28, 87, 88)
    );
    assert_eq!((shared_srv_format(23), shared_srv_format(9)), (24, 10));
    assert_eq!(
        (
            shared_srv_format(29),
            shared_srv_format(91),
            shared_srv_format(93)
        ),
        (29, 91, 93)
    );
    // Pixel-ring dynamic textures always use UNORM so sRGB-encoded bytes stay sRGB-encoded (input 0).
    assert_eq!(
        (view_format(29), view_format(91), view_format(93)),
        (28, 87, 88)
    );
    assert_eq!(input_of(view_format(29), 0), 0);
    assert_eq!(input_of(view_format(91), 0), 0);
    assert_eq!(Display::SDR.swap_format(), (87, 0));
    assert_eq!(
        Display {
            hdr: true,
            sdr_white: 3.0,
            refresh_hz: 60
        }
        .swap_format(),
        (10, 10)
    );
    // CAS sharpening activates only when enabled AND upscaling.
    let p_up = Display::SDR.params(
        0,
        FULL_UV,
        (640, 360),
        PaneRect {
            x: 0,
            y: 0,
            width: 960,
            height: 540,
        },
        true,
        0,
    );
    assert!(p_up.sharpen > 0.0);
    let p_off = Display::SDR.params(
        0,
        FULL_UV,
        (640, 360),
        PaneRect {
            x: 0,
            y: 0,
            width: 960,
            height: 540,
        },
        false,
        0,
    );
    assert_eq!(p_off.sharpen, 0.0);
    let p_native = Display::SDR.params(
        0,
        FULL_UV,
        (960, 540),
        PaneRect {
            x: 0,
            y: 0,
            width: 960,
            height: 540,
        },
        true,
        0,
    );
    assert_eq!(p_native.sharpen, 0.0, "1:1 native pane skips CAS");
}

/// Typed `_SRGB` shared textures (e.g. from a D3D11 virtual swapchain) must open with an
/// `_SRGB` SRV and composite accurately on both SDR and HDR displays without double-decoding.
#[test]
fn typed_srgb_shared_textures_render_without_double_decode() {
    use peerparty_protocol::frame_ring::COLOR_SPACE_SRGB;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            16,
            16,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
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
        unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    assert!(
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

    // Linear 0.21586 hardware-encodes to sRGB 0.5 (0x80) when cleared via an _SRGB RTV.
    let sets = [
        shared_set(
            dev,
            ctx,
            29,
            [0.215_86, 0.215_86, 0.215_86, 1.0],
            COLOR_SPACE_SRGB,
        ),
        shared_set(
            dev,
            ctx,
            91,
            [0.215_86, 0.215_86, 0.215_86, 1.0],
            COLOR_SPACE_SRGB,
        ),
    ];
    let mut r = Renderer::new(
        hwnd,
        luid_of(surface_again(&sets[0].0).textures[0]).unwrap(),
    )
    .expect("a renderer");
    let hdr = Display {
        hdr: true,
        sdr_white: 2.5,
        refresh_hz: 60,
    };

    for (idx, label) in [(0, "R8G8B8A8_UNORM_SRGB"), (1, "B8G8R8A8_UNORM_SRGB")] {
        // SDR display: linear sample re-encoded to sRGB 0x80 (not dark linear ~0x37).
        let t_sdr = draw_for(&mut r, &sets, 87, Display::SDR, idx);
        let px = read(&r, t_sdr, 16, 16)[8 * 16 + 8];
        let g = (px >> 8) & 0xff;
        assert!(
            (126..=130).contains(&g),
            "{label} on SDR display: got {g:#x}, expected ~0x80"
        );
        release(t_sdr);

        // HDR display: linear sample scaled directly by sdr_white (no double srgb_decode).
        let t_hdr = draw_for(&mut r, &sets, 10, hdr, idx);
        let p = read_float(&r, t_hdr, 16, 16, 8, 8);
        near(p[1], 0.215_86 * 2.5, label);
        release(t_hdr);
    }

    drop(r);
    for (_, objects) in sets {
        for o in objects {
            release(o);
        }
    }
    release(ctx);
    release(dev);
    unsafe { DestroyWindow(hwnd) };
}

/// Upscaling a low-res high-contrast pattern with CAS ON sharpens mid-edge contrast
/// relative to plain bilinear (CAS OFF) while staying strictly bounded in [min, max].
#[test]
fn cas_upscaling_sharpens_edges_and_can_be_disabled() {
    use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let dir = std::env::temp_dir().join(format!("peerparty-gpu-cas-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (sw, sh) = (8u32, 8u32);
    let stride = sw * 4;
    let mut bytes = vec![0u8; pixels_size(stride, sh).unwrap()];
    let s0 = slot_bytes(stride, sh).unwrap();
    let _ = s0;
    // Left half dark grey (40), right half light grey (215): bilinear blends across the
    // middle columns when scaled 4x to 32x32, while CAS steepens that edge cleanly.
    for y in 0..sh {
        for x in 0..sw {
            let v = if x < sw / 2 { 40u8 } else { 215u8 };
            let off = (y * stride + x * 4) as usize;
            bytes[off..off + 4].copy_from_slice(&[v, v, v, 0xff]);
        }
    }
    let path = dir.join("pixels-cas-1");
    std::fs::write(&path, &bytes).unwrap();
    let m = SurfaceMsg {
        pid: 1,
        generation: 1,
        textures: Vec::new(),
        content: 0,
        release: 0,
        width: sw,
        height: sh,
        format: 87,
        api: "d3d11".into(),
        color_space: 0,
        pixels: Some(path.to_string_lossy().into_owned()),
        stride,
    };
    let s = Arc::new(SharedSurface::duplicate(&m).expect("pixel file maps"));
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            32,
            32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    let mut r = Renderer::new(hwnd, default_luid().expect("adapter")).expect("renderer");
    r.display = Display::SDR;
    let desc = TexDesc {
        width: 32,
        height: 32,
        mips: 1,
        array: 1,
        format: 87,
        samples: 1,
        quality: 0,
        usage: 0,
        bind: 0x20,
        cpu: 0,
        misc: 0,
    };
    let mut target = 0usize;
    assert!(
        vcall!(
            r.dev,
            5,
            fn(*const TexDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut target
        ) >= 0
    );
    let mut rtv = 0usize;
    assert!(
        vcall!(
            r.dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            target,
            0,
            &mut rtv
        ) >= 0
    );

    let mut pane = Pane {
        opened: r.open(&s),
        ..Default::default()
    };
    r.upload(pane.opened.as_mut().unwrap(), 0, 1);

    // Draw with CAS OFF (plain bilinear).
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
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
    r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))]);
    let plain = read(&r, target, 32, 32);

    // Draw with CAS ON.
    pane.draw.sharpen = true;
    r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))]);
    let sharp = read(&r, target, 32, 32);

    // Check mid-row pixels across the vertical edge: every pixel stays bounded in [40, 215],
    // and the transition pixels just left/right of the seam become sharper (higher contrast).
    let row = 16 * 32;
    for x in 0..32 {
        let v = sharp[row + x] & 0xff;
        assert!(
            (40..=215).contains(&v),
            "no ringing/overshoot at x={x}: {v}"
        );
    }
    let plain_diff = (plain[row + 16] & 0xff) as i32 - (plain[row + 15] & 0xff) as i32;
    let sharp_diff = (sharp[row + 16] & 0xff) as i32 - (sharp[row + 15] & 0xff) as i32;
    assert!(
        sharp_diff > plain_diff,
        "CAS increased edge contrast ({sharp_diff} vs {plain_diff})"
    );

    release(rtv);
    release(target);
    drop(pane);
    drop(r);
    drop(s);
    unsafe { DestroyWindow(hwnd) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn want_composition_enables_hwnd_flip_for_opaque_sdr_vsync_and_tearing() {
    assert!(
        want_composition(true, 0, true, false),
        "transparency needs DirectComposition"
    );
    assert!(
        want_composition(true, 1, true, false),
        "transparency under VSync needs DirectComposition"
    );
    assert!(
        !want_composition(false, 1, true, false),
        "opaque SDR VSync uses HWND Independent Flip"
    );
    assert!(
        !want_composition(false, 1, false, false),
        "opaque SDR VSync uses HWND Independent Flip even without tearing"
    );
    assert!(
        !want_composition(false, 2, true, false),
        "half-rate SDR VSync uses HWND Independent Flip"
    );
    assert!(
        want_composition(false, 0, false, false),
        "unsynced without tearing stays on DirectComposition"
    );
    assert!(
        want_composition(false, 0, true, true),
        "HDR scRGB stays on DirectComposition"
    );
    assert!(
        want_composition(false, 1, true, true),
        "HDR scRGB VSync stays on DirectComposition"
    );
    assert!(
        !want_composition(false, 0, true, false),
        "unsynced SDR with tearing uses HWND flip"
    );
}

#[test]
fn late_latch_window_scales_cleanly_with_refresh_and_divisor() {
    let w60 = late_latch_window(60, 1);
    assert_eq!(w60, std::time::Duration::from_micros(16_666 - 2_500));
    let w120 = late_latch_window(120, 1);
    assert_eq!(w120, std::time::Duration::from_micros(8_333 - 2_083));
    let w240 = late_latch_window(240, 1);
    assert_eq!(w240, std::time::Duration::from_micros(4_166 - 1_041));
    let w60_half = late_latch_window(60, 2);
    assert_eq!(w60_half, std::time::Duration::from_micros(33_333 - 2_500));
}

/// An unsignalled content fence (an in-flight GPU copy or a stalled/dying copy) must
/// never block the compositor CPU thread or unpin the previously completed slot:
/// `any_fresh` and `take_frames` return immediately, arm the frame event via
/// `SetEventOnCompletion`, and take the new slot as soon as the fence completes.
#[test]
fn unready_content_fence_falls_back_to_previous_slot_without_stalling() {
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            32,
            32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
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
        unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    assert!(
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
    let ctx4 = query(ctx, &IID_ID3D11DEVICECONTEXT4);
    let (m, objects) = shared_set(dev, ctx, 87, [0.0, 1.0, 0.0, 1.0], 0);
    let content_fence = objects[SLOTS];

    let surface = Arc::new(surface_again(&m));
    let ring = RingBlock::create(std::process::id()).expect("ring block");
    let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!frames.is_null());
    let mut r = Renderer::new(hwnd, luid_of(surface.textures[0]).unwrap()).expect("renderer");
    let mut pane = Pane::default();
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: Some(ring.clone()),
        surface: Some(surface.clone()),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    };
    pane.opened = r.open(&surface);
    assert!(pane.opened.is_some());

    // Frame 1 in slot 0: signal content fence to 1 and wait for completion via `frames`.
    ring.header().publish(1, 0, 1);
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 1);
    vcall!(ctx, 111, fn() -> ());
    if !any_fresh(std::slice::from_mut(&mut pane), frames) {
        assert_eq!(unsafe { WaitForSingleObject(frames, 1000) }, WAIT_OBJECT_0);
    }
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let mut dirty = false;
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(
        take,
        vec![Some((0, 0))],
        "CPU-verified frame passes ready=0 (no GPU wait)"
    );
    assert_eq!(taken, vec![true]);
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        1 << 32,
        "reading pinned on slot 0"
    );

    // Frame 2 in slot 1 (ready=2) AND Frame 3 in slot 2 (ready=3), both unready ->
    // returns immediately (zero CPU timer-tick stall), reports not fresh, arms `frames`
    // for the earliest pending fence (2), and keeps slot 0 pinned.
    ring.header().publish(1, 1, 2);
    ring.header().publish(1, 2, 3);
    let t0 = std::time::Instant::now();
    assert!(
        !any_fresh(std::slice::from_mut(&mut pane), frames),
        "unready fences do not trigger a stale present"
    );
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(50),
        "non-blocking fence check"
    );
    assert!(!fresh);
    assert_eq!(
        take,
        vec![Some((0, 0))],
        "redraws previously completed slot 0"
    );
    assert_eq!(
        taken,
        vec![true],
        "still releases redrawn active-generation slot 0"
    );
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        1 << 32,
        "reading still protects slot 0"
    );

    // Once the producer signals content fence to 2 (while Frame 3 in slot 2 is STILL
    // in flight!), `frames` wakes immediately and completed slot 1 is taken without
    // being starved by pipelined slot 2.
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 2);
    vcall!(ctx, 111, fn() -> ());
    assert_eq!(
        unsafe { WaitForSingleObject(frames, 1000) },
        WAIT_OBJECT_0,
        "SetEventOnCompletion must wake frames"
    );
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((1, 0))]);
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 1);

    // Now Frame 3 completes -> `frames` wakes and slot 2 is taken.
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 3);
    vcall!(ctx, 111, fn() -> ());
    assert_eq!(
        unsafe { WaitForSingleObject(frames, 1000) },
        WAIT_OBJECT_0,
        "SetEventOnCompletion must wake frames for pipelined slot 2"
    );
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((2, 0))]);
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 2);
    if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
        assert_ne!(
            r.dcomp_dev, 0,
            "DirectComposition device bound when dcomp.dll is present"
        );
        assert_ne!(r.dcomp_target, 0);
        assert_ne!(r.dcomp_visual, 0);
    }

    drop(pane);
    drop(r);
    drop(surface);
    unsafe { CloseHandle(frames) };
    for o in objects {
        release(o);
    }
    release(ctx4);
    release(ctx);
    release(dev);
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn present_args_only_allow_tearing_when_unsynced_on_hwnd_flip() {
    assert_eq!(
        present_args(0, false, true),
        (0, DXGI_PRESENT_ALLOW_TEARING)
    );
    assert_eq!(present_args(0, false, false), (0, 0));
    assert_eq!(
        present_args(0, true, true),
        (0, 0),
        "DirectComposition cannot use ALLOW_TEARING"
    );
    assert_eq!(
        present_args(1, false, true),
        (1, 0),
        "sync_interval > 0 forbids ALLOW_TEARING"
    );
    assert_eq!(present_args(2, false, true), (2, 0));
    assert_eq!(
        present_args(9, false, true),
        (4, 0),
        "clamped to DXGI max sync interval 4"
    );
}

/// Switching the live swap chain from DirectComposition to an opaque HWND flip-model
/// swap chain (Independent Flip / tearing-capable) and back succeeds on the same HWND
/// without recreating the D3D11 device.
#[test]
fn swap_chain_switches_between_dcomp_and_hwnd_flip_cleanly() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null());
    let mut r =
        Renderer::new_with_mode(hwnd, default_luid().expect("an adapter"), true).expect("renderer");
    let orig_dev = r.dev;
    if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
        assert!(r.composition, "starts in DirectComposition mode");
        assert_ne!(r.dcomp_dev, 0);
    }
    // Switch to opaque HWND flip-model swap chain.
    assert!(
        r.switch_swap_chain(false),
        "switching to HWND flip-model swap chain must succeed"
    );
    assert!(!r.composition);
    assert_eq!(r.dcomp_dev, 0);
    assert_eq!(
        r.dev, orig_dev,
        "D3D11 device stays alive across swap chain switch"
    );
    assert!(
        r.target(None).is_some(),
        "backbuffer RTV ready on HWND flip swap chain"
    );
    let (interval, flags) = present_args(0, r.composition, r.allow_tearing);
    let hr = vcall!(r.swap, 8, fn(u32, u32) -> i32, interval, flags);
    assert!(
        hr >= 0,
        "Present({interval}, {flags:#x}) on HWND flip swap chain failed: {hr:#x}"
    );

    // Switch back to DirectComposition (e.g. if a player exits and a GDI label shows).
    if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
        assert!(
            r.switch_swap_chain(true),
            "switching back to DirectComposition must succeed"
        );
        assert!(r.composition);
        assert_ne!(r.dcomp_dev, 0);
        assert_eq!(r.dev, orig_dev);
        assert!(
            r.target(None).is_some(),
            "backbuffer RTV ready on DirectComposition swap chain"
        );
        // DirectComposition swap chain can pre-resize larger than the 64x64 HWND.
        assert!(
            r.target(Some((128, 96))).is_some(),
            "DirectComposition target_size_override resizes independently of HWND"
        );
        assert_eq!(r.size, (128, 96));
        let hr = vcall!(r.swap, 8, fn(u32, u32) -> i32, 1, 0);
        assert!(
            hr >= 0,
            "Present(1, 0) on DirectComposition failed: {hr:#x}"
        );
    }
    drop(r);
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn stage_transform_maps_rects_and_params_encodes_rotation() {
    let st = StageTransform {
        source_size: (1920, 1080),
        dest_rect: [96.0, 108.0, 960.0, 540.0],
    };
    let mapped = st.map_rect(PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    });
    assert_eq!(
        mapped,
        PaneRect {
            x: 576,
            y: 108,
            width: 480,
            height: 540
        }
    );
    // 90° CW swaps effective width/height when evaluating CAS upscaling.
    let p = Display::SDR.params(
        0,
        FULL_UV,
        (1080, 960),
        PaneRect {
            x: 0,
            y: 0,
            width: 960,
            height: 1080,
        },
        true,
        1,
    );
    assert_eq!(p.rotation, 1);
    assert_eq!(
        p.sharpen, 0.0,
        "1080x960 rotated 90° into 960x1080 is 1:1, not upscaled"
    );
    let p_up = Display::SDR.params(
        0,
        FULL_UV,
        (540, 480),
        PaneRect {
            x: 0,
            y: 0,
            width: 960,
            height: 1080,
        },
        true,
        1,
    );
    assert!(
        p_up.sharpen > 0.0,
        "half-res rotated pane should trigger CAS sharpening"
    );
}

#[test]
fn set_failed_tracks_per_pane_and_device_failure_states() {
    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        device_failed: AtomicBool::new(false),
        ui: Mutex::new(UiLayers::default()),
        stage: Mutex::new((0, None)),
        sync_interval: AtomicU32::new(1),
        need_transparency: AtomicBool::new(true),
        session_any_visible: AtomicBool::new(false),
        presented_rev: std::sync::atomic::AtomicU64::new(0),
        presented_size: std::sync::atomic::AtomicU64::new(0),
        target_size_override: std::sync::atomic::AtomicU64::new(0),
        composition_active: AtomicBool::new(false),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(false),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    };
    let dummy = Arc::new(SharedSurface {
        generation: 1,
        pid: 1,
        textures: [std::ptr::null_mut(); SLOTS],
        content: std::ptr::null_mut(),
        release: std::ptr::null_mut(),
        format: 87,
        color_space: 0,
        size: (64, 64),
        pixels: None,
    });
    let mut panes = vec![Pane::default(), Pane::default()];
    set_failed(&shared, &panes, false);
    assert!(!shared.device_failed.load(Ordering::Acquire));
    assert_eq!(*shared.failed.lock(), vec![false, false]);

    panes[1].failed = Some(dummy);
    set_failed(&shared, &panes, false);
    assert_eq!(*shared.failed.lock(), vec![false, true]);

    set_failed(&shared, &panes, true);
    assert!(shared.device_failed.load(Ordering::Acquire));
    assert_eq!(*shared.failed.lock(), vec![false, true]);

    reset_gpu(&mut panes);
    set_failed(&shared, &panes, false);
    assert!(!shared.device_failed.load(Ordering::Acquire));
    assert_eq!(*shared.failed.lock(), vec![false, false]);
}

#[test]
fn target_size_override_packs_and_applies_only_to_composition() {
    assert_eq!(pack_size_override(None), 0);
    assert_eq!(pack_size_override(Some((0, 1440))), 0);
    assert_eq!(pack_size_override(Some((3440, 0))), 0);
    assert_eq!(unpack_size_override(0), None);
    let packed = pack_size_override(Some((3440, 1440)));
    assert_eq!(unpack_size_override(packed), Some((3440, 1440)));

    assert_eq!(
        resolve_target_size(true, (1280, 720), Some((3440, 1440))),
        (3440, 1440)
    );
    assert_eq!(resolve_target_size(true, (1280, 720), None), (1280, 720));
    assert_eq!(
        resolve_target_size(true, (1280, 720), Some((0, 1440))),
        (1280, 720)
    );
    assert_eq!(
        resolve_target_size(false, (1280, 720), Some((3440, 1440))),
        (1280, 720)
    );
}

#[test]
fn atomic_underlay_with_size_override_clears_hold_and_updates_size() {
    let wake_evt = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    let frames_evt = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!wake_evt.is_null() && !frames_evt.is_null());
    let shared = Arc::new(Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        device_failed: AtomicBool::new(false),
        ui: Mutex::new(UiLayers::default()),
        stage: Mutex::new((0, None)),
        sync_interval: AtomicU32::new(1),
        need_transparency: AtomicBool::new(true),
        session_any_visible: AtomicBool::new(false),
        presented_rev: std::sync::atomic::AtomicU64::new(0),
        presented_size: std::sync::atomic::AtomicU64::new(0),
        target_size_override: std::sync::atomic::AtomicU64::new(0),
        composition_active: AtomicBool::new(true),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(true),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    });
    let gpu = Gpu {
        shared: shared.clone(),
        wake: Arc::new(WakeHandle::new(wake_evt)),
        _frames: Arc::new(Handle(frames_evt)),
        event_name: String::new(),
        thread: None,
        left_running: false,
    };
    gpu.set_underlay_with_size_override(
        Some(crate::gpu_egui::EguiLayer {
            shapes: Vec::new(),
            pixels_per_point: 1.25,
        }),
        eframe::egui::TexturesDelta::default(),
        Some((3440, 1440)),
    );
    assert!(!shared.hold_frame.load(Ordering::Acquire));
    assert!(shared.instant_present.load(Ordering::Acquire));
    assert_eq!(
        unpack_size_override(shared.target_size_override.load(Ordering::Acquire)),
        Some((3440, 1440))
    );
    assert_eq!(shared.ui.lock().rev, 1);

    // Clearing the override resets it quietly without incrementing `ui.rev`.
    gpu.clear_target_size_override();
    assert_eq!(shared.target_size_override.load(Ordering::Acquire), 0);
    assert_eq!(shared.ui.lock().rev, 1);
}

#[test]
fn project_cursor_pos_matches_rotated_input_mapping() {
    let dest = PaneRect {
        x: 100,
        y: 50,
        width: 800,
        height: 600,
    };
    let src = (1280u32, 720u32);
    let uv = [0.1, 0.2, 0.9, 0.8];
    for rot in 0..4u8 {
        let (cx, cy) = (340, 210);
        let (gx, gy) =
            crate::geometry::map_point_to_source_uv_rotated(cx, cy, dest, uv, src.0, src.1, rot)
                .expect("mapped");
        let (sx, sy) = super::draw::project_cursor_pos(gx, gy, src, dest, uv, rot);
        assert!(
            (sx - cx as f32).abs() <= 2.0 && (sy - cy as f32).abs() <= 2.0,
            "rot={rot}: expected ({cx}, {cy}), got ({sx}, {sy}) via game ({gx}, {gy})"
        );
    }
}

#[test]
fn sync_shared_want_releases_replaced_ring_and_preserves_swapped_rings() {
    use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN, FLAG_SYNC_WANTED};

    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        device_failed: AtomicBool::new(false),
        ui: Mutex::new(UiLayers::default()),
        stage: Mutex::new((0, None)),
        sync_interval: AtomicU32::new(1),
        need_transparency: AtomicBool::new(true),
        session_any_visible: AtomicBool::new(false),
        presented_rev: std::sync::atomic::AtomicU64::new(0),
        presented_size: std::sync::atomic::AtomicU64::new(0),
        target_size_override: std::sync::atomic::AtomicU64::new(0),
        composition_active: AtomicBool::new(false),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(false),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    };
    let ring_a = Arc::new(RingBlock::create(std::process::id()).expect("ring a"));
    let ring_b = Arc::new(RingBlock::create(std::process::id()).expect("ring b"));
    let ring_c = Arc::new(RingBlock::create(std::process::id()).expect("ring c"));
    for r in [&ring_a, &ring_b, &ring_c] {
        r.header().set_flag(FLAG_SYNC_WANTED, true);
        r.header().set_flag(FLAG_COMPOSITOR_LIVE, true);
    }
    ring_a.header().set_flag(FLAG_HIDDEN, true);

    let dummy_surface = |generation: u32| {
        Arc::new(SharedSurface {
            generation,
            pid: 1,
            textures: [std::ptr::null_mut(); SLOTS],
            content: std::ptr::null_mut(),
            release: std::ptr::null_mut(),
            format: 87,
            color_space: 0,
            size: (64, 64),
            pixels: None,
        })
    };
    let make_draw = |ring: &Arc<RingBlock>, surf: Arc<SharedSurface>| PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: Some(Arc::clone(ring)),
        surface: Some(surf),
        input: None,
        accent: [0xff, 0xff, 0xff, 0xff],
        toast: None,
        hud: None,
        preview: false,
    };

    let mut panes = Vec::new();
    let mut seen = u64::MAX;
    let mut dirty = false;

    // Install ring_a in slot 0 with a recorded frame count.
    {
        let mut w = shared.want.lock();
        w.0 = 1;
        w.1 = vec![make_draw(&ring_a, dummy_surface(1))];
    }
    sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
    panes[0].shown.presented(Some(1));
    assert_eq!(panes[0].shown.presents, 1);

    // Replace slot 0 with ring_b and add slot 1 with ring_c: ring_a must be released and stats reset.
    {
        let mut w = shared.want.lock();
        w.0 = 2;
        w.1 = vec![
            make_draw(&ring_b, dummy_surface(2)),
            make_draw(&ring_c, dummy_surface(3)),
        ];
    }
    sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
    assert!(
        !ring_a.header().sync_active(),
        "replaced ring must clear FLAG_COMPOSITOR_LIVE"
    );
    assert!(
        !ring_a.header().hidden(),
        "replaced ring must clear FLAG_HIDDEN"
    );
    assert_eq!(
        panes[0].shown.presents, 0,
        "replacing ring must reset pane frame stats"
    );

    // Swap slots 0 and 1 (ring_b <-> ring_c): neither active ring should be cleared.
    {
        let mut w = shared.want.lock();
        w.0 = 3;
        w.1 = vec![
            make_draw(&ring_c, dummy_surface(3)),
            make_draw(&ring_b, dummy_surface(2)),
        ];
    }
    sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
    assert!(
        ring_b.header().sync_active(),
        "swapped ring_b must stay live"
    );
    assert!(
        ring_c.header().sync_active(),
        "swapped ring_c must stay live"
    );
}

#[test]
fn pipelined_fence_limit_enforces_stall_and_depth_guards() {
    // Healthy pane with 1 frame in flight pipelines to `done + 1`.
    assert_eq!(pipelined_fence_limit(true, 1, 1, 0, false, Some(2)), 2);
    // First frame (`done == 0`) always waits for CPU completion to prove the fence is alive.
    assert_eq!(pipelined_fence_limit(true, 0, 0, 0, false, Some(1)), 0);
    // Preview / disabled pipelining stays strictly CPU-completed.
    assert_eq!(pipelined_fence_limit(false, 1, 1, 0, false, Some(2)), 1);
    // Prior pipelined wait still in flight blocks stacking a second wait.
    assert_eq!(pipelined_fence_limit(true, 1, 2, 0, false, Some(3)), 1);
    // Stall cooldown falls back to strict CPU-completed gating.
    assert_eq!(pipelined_fence_limit(true, 5, 5, 1, false, Some(6)), 5);
    // An unshown CPU-completed frame is drawn before skipping ahead to an in-flight frame.
    assert_eq!(pipelined_fence_limit(true, 2, 1, 0, true, Some(3)), 2);
    // Producer backed up with 2+ uncompleted frames falls back to CPU-completed gating.
    assert_eq!(pipelined_fence_limit(true, 1, 1, 0, false, Some(3)), 1);
    // No newer published frame needs no pipelining.
    assert_eq!(pipelined_fence_limit(true, 4, 4, 0, false, Some(4)), 4);
    assert_eq!(pipelined_fence_limit(true, 4, 4, 0, false, None), 4);
}

#[test]
fn healthy_single_in_flight_frame_pipelines_on_gpu_without_backwards_regression() {
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            32,
            32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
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
        unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    assert!(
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
    let ctx4 = query(ctx, &IID_ID3D11DEVICECONTEXT4);
    let (m, objects) = shared_set(dev, ctx, 87, [0.0, 1.0, 0.0, 1.0], 0);
    let content_fence = objects[SLOTS];

    let surface = Arc::new(surface_again(&m));
    let ring = RingBlock::create(std::process::id()).expect("ring block");
    let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!frames.is_null());
    let mut r = Renderer::new(hwnd, luid_of(surface.textures[0]).unwrap()).expect("renderer");
    let mut pane = Pane::default();
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: Some(ring.clone()),
        surface: Some(surface.clone()),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    };
    pane.opened = r.open(&surface);
    assert!(pane.opened.is_some());

    // Frame 1 (slot 0, ready=1) completes on GPU first (`done == 1`).
    ring.header().publish(1, 0, 1);
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 1);
    vcall!(ctx, 111, fn() -> ());
    if !any_fresh(std::slice::from_mut(&mut pane), frames) {
        assert_eq!(unsafe { WaitForSingleObject(frames, 1000) }, WAIT_OBJECT_0);
    }
    let mut dirty = false;
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((0, 0))]);
    assert_eq!(taken, vec![true]);

    // Single in-flight Frame 2 (slot 1, ready=2) while `done == 1`: pipelines immediately
    // with GPU fence value `2` (`ID3D11DeviceContext4::Wait`), pinning `reading` on slot 1.
    ring.header().publish(1, 1, 2);
    assert!(
        any_fresh(std::slice::from_mut(&mut pane), frames),
        "healthy single in-flight frame is fresh"
    );
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(
        take,
        vec![Some((1, 2))],
        "passes non-zero content fence for GPU-to-GPU Wait"
    );
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 1);

    // While fence 2 is still uncompleted (`done == 1`), a redraw must NOT regress backwards
    // to completed slot 0, and publishing Frame 3 (ready=3) must NOT stack a 2nd GPU wait.
    ring.header().publish(1, 2, 3);
    assert!(
        !any_fresh(std::slice::from_mut(&mut pane), frames),
        "cannot stack a 2nd GPU wait while fence 2 is pending"
    );
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(!fresh);
    assert_eq!(
        take,
        vec![Some((1, 2))],
        "redraws slot 1 instead of regressing to slot 0"
    );
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 1);

    // Once fence 2 completes (`done == 2`), Frame 3 (ready=3) is now 1 frame in flight and
    // pipelines cleanly with GPU fence value `3`.
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 2);
    vcall!(ctx, 111, fn() -> ());
    assert_eq!(
        unsafe { WaitForSingleObject(frames, 1000) },
        WAIT_OBJECT_0,
        "wakes when fence 2 finishes"
    );
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((2, 3))]);
    assert_eq!(taken, vec![true]);

    // Putting the pane into stall cooldown forces strict CPU completion until cooldown clears.
    pane.opened.as_mut().unwrap().stall_cooldown = STALL_COOLDOWN_PRESENTS;
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 3);
    vcall!(ctx, 111, fn() -> ());
    while content_completed(pane.opened.as_ref().unwrap()) < Some(3) {
        std::thread::yield_now();
    }
    ring.header().publish(1, 0, 4);
    assert!(
        !any_fresh(std::slice::from_mut(&mut pane), frames),
        "stall cooldown disables pipelining"
    );

    drop(pane);
    drop(r);
    drop(surface);
    unsafe { CloseHandle(frames) };
    for o in objects {
        release(o);
    }
    release(ctx4);
    release(ctx);
    release(dev);
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn dynamic_hud_and_toast_textures_reuse_allocation_when_size_matches() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null());
    let r = Renderer::new(hwnd, default_luid().expect("adapter")).expect("renderer");
    let mut pane = Pane::default();

    let mk = |w: u32, h: u32, v: u8| {
        Arc::new(PaneToast {
            x: 0,
            y: 0,
            width: w,
            height: h,
            bgra: vec![v; (w * h * 4) as usize],
        })
    };
    pane.draw.hud = Some(mk(16, 8, 0x40));
    let srv1 = r.sync_hud_tex(&mut pane).expect("initial hud srv");
    let tex1 = pane.hud_tex.as_ref().unwrap().tex;

    // New bitmap with identical dimensions updates in place via Map(WRITE_DISCARD).
    pane.draw.hud = Some(mk(16, 8, 0x80));
    let srv2 = r.sync_hud_tex(&mut pane).expect("updated hud srv");
    assert_eq!(srv2, srv1, "SRV reused in place when dimensions match");
    assert_eq!(
        pane.hud_tex.as_ref().unwrap().tex,
        tex1,
        "D3D11 texture reused in place"
    );

    // Different dimensions reallocate texture and SRV cleanly.
    pane.draw.hud = Some(mk(24, 8, 0xc0));
    let srv3 = r.sync_hud_tex(&mut pane).expect("resized hud srv");
    assert_ne!(srv3, 0);
    assert_eq!(pane.hud_tex.as_ref().unwrap().width, 24);

    drop(pane);
    drop(r);
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn sync_shared_ui_shares_arc_egui_layers_without_deep_clone() {
    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        device_failed: AtomicBool::new(false),
        ui: Mutex::new(UiLayers::default()),
        stage: Mutex::new((0, None)),
        sync_interval: AtomicU32::new(1),
        need_transparency: AtomicBool::new(true),
        session_any_visible: AtomicBool::new(false),
        presented_rev: std::sync::atomic::AtomicU64::new(0),
        presented_size: std::sync::atomic::AtomicU64::new(0),
        target_size_override: std::sync::atomic::AtomicU64::new(0),
        composition_active: AtomicBool::new(false),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(false),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    };

    let underlay_arc = Arc::new(crate::gpu_egui::EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.25,
    });
    let overlay_arc = Arc::new(crate::gpu_egui::EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.5,
    });
    {
        let mut ui = shared.ui.lock();
        ui.underlay = Some(Arc::clone(&underlay_arc));
        ui.overlay = Some(Arc::clone(&overlay_arc));
        ui.rev = 1;
    }

    let mut ui_seen = 0u64;
    let mut underlay = None;
    let mut overlay = None;
    let mut underlay_cache = crate::gpu_egui::EguiTextureCache::default();
    let mut overlay_cache = crate::gpu_egui::EguiTextureCache::default();
    let mut dirty = false;

    super::render_loop::sync_shared_ui(
        &shared,
        None,
        &mut ui_seen,
        &mut underlay,
        &mut overlay,
        &mut underlay_cache,
        &mut overlay_cache,
        &mut dirty,
    );

    assert!(dirty);
    assert_eq!(ui_seen, 1);
    assert!(Arc::ptr_eq(
        underlay.as_ref().expect("synced underlay"),
        &underlay_arc
    ));
    assert!(Arc::ptr_eq(
        overlay.as_ref().expect("synced overlay"),
        &overlay_arc
    ));
}

#[test]
fn waitable_timeout_sets_stall_cooldown_and_previous_preserves_pending_fence() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            32,
            32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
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
        unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    assert!(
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
    let ctx4 = query(ctx, &IID_ID3D11DEVICECONTEXT4);
    let (m, objects) = shared_set(dev, ctx, 87, [0.0, 1.0, 0.0, 1.0], 0);
    let content_fence = objects[SLOTS];

    let surface = Arc::new(surface_again(&m));
    let ring = RingBlock::create(std::process::id()).expect("ring block");
    let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!frames.is_null());
    let mut r = Renderer::new(hwnd, luid_of(surface.textures[0]).unwrap()).expect("renderer");
    let mut pane = Pane::default();
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: Some(ring.clone()),
        surface: Some(surface.clone()),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    };
    pane.opened = r.open(&surface);
    assert!(pane.opened.is_some());

    // Frame 1 completes (`done == 1`), then Frame 2 pipelines (`last_submitted_fence == 2`).
    ring.header().publish(1, 0, 1);
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 1);
    vcall!(ctx, 111, fn() -> ());
    while content_completed(pane.opened.as_ref().unwrap()) < Some(1) {
        std::thread::yield_now();
    }
    let mut dirty = false;
    let _ = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    ring.header().publish(1, 1, 2);
    let (_, take, _) = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert_eq!(take, vec![Some((1, 2))]);
    pane.opened.as_mut().unwrap().last_present_waited = true;

    // Waitable timeout while fence 2 is still unfinished puts the pane in stall cooldown
    // and reports an active GPU wait (even across repeated timeouts).
    assert!(note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));
    assert_eq!(
        pane.opened.as_ref().unwrap().stall_cooldown,
        STALL_COOLDOWN_PRESENTS
    );
    assert!(!pane.opened.as_ref().unwrap().last_present_waited);
    assert!(note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));

    // Moving an in-flight `opened` into `previous` keeps waiting on fence 2 until it completes.
    pane.previous = pane.opened.take();
    let (_, take_prev, _) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert_eq!(
        take_prev,
        vec![Some((1, 2))],
        "previous set preserves pending GPU fence wait"
    );

    // Once fence 2 completes, `previous` no longer emits a GPU wait.
    vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 2);
    vcall!(ctx, 111, fn() -> ());
    while content_completed(pane.previous.as_ref().unwrap()) < Some(2) {
        std::thread::yield_now();
    }
    let (_, take_prev_done, _) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert_eq!(take_prev_done, vec![Some((1, 0))]);

    // After fence 2 completes, a waitable timeout with `last_present_waited` set consumes it
    // once and sets cooldown; a second timeout returns `false` so real swap-chain stalls fall back.
    pane.opened = pane.previous.take();
    pane.opened.as_mut().unwrap().stall_cooldown = 0;
    pane.opened.as_mut().unwrap().last_present_waited = true;
    assert!(note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));
    assert_eq!(
        pane.opened.as_ref().unwrap().stall_cooldown,
        STALL_COOLDOWN_PRESENTS
    );
    assert!(!note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));

    drop(pane);
    drop(r);
    drop(surface);
    unsafe { CloseHandle(frames) };
    for o in objects {
        release(o);
    }
    release(ctx4);
    release(ctx);
    release(dev);
    unsafe { DestroyWindow(hwnd) };
}
