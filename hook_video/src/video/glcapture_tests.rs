use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext};

use super::super::super::capture;
use super::super::com;

/// PIXELFORMATDESCRIPTOR.
#[repr(C)]
#[derive(Default)]
struct Pfd {
    size: u16,
    version: u16,
    flags: u32,
    pixel_type: u8,
    color_bits: u8,
    rest: [u8; 22],
    layer_type: u8,
    reserved: u8,
    masks: [u32; 3],
}

/// A hidden window's OpenGL back buffer cleared magenta, copied as a `SwapBuffers`
/// copies it (skipped where the driver can't share textures with Direct3D): it arrives
/// in the published slot's Direct3D 11 texture, top row first.
#[test]
fn opengl_frames_reach_a_d3d11_device() {
    let _turn = capture::tests::scoped_capture_test();
    let win = com::HiddenWindow::new().unwrap();
    // SAFETY: `win.0` is a valid hidden window handle owned for the duration of the test.
    let dc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(win.0) } as usize;
    let gdi = com::load("gdi32.dll");
    type Choose = unsafe extern "system" fn(usize, *const Pfd) -> i32;
    type SetFormat = unsafe extern "system" fn(usize, i32, *const Pfd) -> i32;
    // SAFETY: `ChoosePixelFormat` matches `Choose`.
    let choose: Choose =
        unsafe { std::mem::transmute(com::proc(gdi, c"ChoosePixelFormat").unwrap()) };
    // SAFETY: `SetPixelFormat` matches `SetFormat`.
    let set: SetFormat = unsafe { std::mem::transmute(com::proc(gdi, c"SetPixelFormat").unwrap()) };
    let mut pfd = Pfd {
        size: std::mem::size_of::<Pfd>() as u16,
        version: 1,
        flags: 0x4 | 0x20 | 0x1,
        pixel_type: 0,
        color_bits: 32,
        ..Default::default()
    };
    pfd.rest[14] = 24; // depth bits
    // SAFETY: `dc` is a live window DC and `pfd` is initialized.
    let format = unsafe { choose(dc, &pfd) };
    // SAFETY: `format` is checked positive and `pfd` is initialized.
    assert!(format > 0 && unsafe { set(dc, format, &pfd) } != 0);
    let gl = com::load("opengl32.dll");
    type Create = unsafe extern "system" fn(usize) -> usize;
    type MakeCurrent = unsafe extern "system" fn(usize, usize) -> i32;
    type Delete = unsafe extern "system" fn(usize) -> i32;
    // SAFETY: `wglCreateContext`, `wglMakeCurrent`, and `wglDeleteContext` match their typedefs.
    let create: Create =
        unsafe { std::mem::transmute(com::proc(gl, c"wglCreateContext").unwrap()) };
    // SAFETY: `wglMakeCurrent` matches `MakeCurrent`.
    let make_current: MakeCurrent =
        unsafe { std::mem::transmute(com::proc(gl, c"wglMakeCurrent").unwrap()) };
    // SAFETY: `wglDeleteContext` matches `Delete`.
    let delete_ctx: Delete =
        unsafe { std::mem::transmute(com::proc(gl, c"wglDeleteContext").unwrap()) };
    // SAFETY: `dc` has a valid pixel format set above.
    let game = unsafe { create(dc) };
    // SAFETY: `game` is checked non-zero before calling `wglMakeCurrent`.
    let made_current = game != 0 && unsafe { make_current(dc, game) } != 0;
    if !made_current {
        eprintln!("no usable WGL context: skipped");
        if game != 0 {
            // SAFETY: `game` is non-zero and not current on any thread.
            unsafe { delete_ctx(game) };
        }
        // SAFETY: `dc` was obtained from `GetDC(win.0)`.
        unsafe { windows_sys::Win32::Graphics::Gdi::ReleaseDC(win.0, dc as _) };
        return;
    }
    if super::fns().is_none() {
        eprintln!("no WGL_NV_DX_interop2: skipped");
        // SAFETY: Releases the test WGL context and DC created above.
        unsafe {
            make_current(0, 0);
            delete_ctx(game);
            windows_sys::Win32::Graphics::Gdi::ReleaseDC(win.0, dc as _);
        }
        return;
    }
    type ClearColor = unsafe extern "system" fn(f32, f32, f32, f32);
    type Clear = unsafe extern "system" fn(u32);
    type Scissor = unsafe extern "system" fn(i32, i32, i32, i32);
    type Enable = unsafe extern "system" fn(u32);
    type Finish = unsafe extern "system" fn();
    // SAFETY: OpenGL exports match their corresponding typedefs.
    let clear_color: ClearColor =
        unsafe { std::mem::transmute(com::proc(gl, c"glClearColor").unwrap()) };
    // SAFETY: `glClear` matches `Clear`.
    let clear: Clear = unsafe { std::mem::transmute(com::proc(gl, c"glClear").unwrap()) };
    // SAFETY: `glScissor` matches `Scissor`.
    let scissor: Scissor = unsafe { std::mem::transmute(com::proc(gl, c"glScissor").unwrap()) };
    // SAFETY: `glEnable` matches `Enable`.
    let enable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glEnable").unwrap()) };
    // SAFETY: `glDisable` matches `Enable`.
    let disable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glDisable").unwrap()) };
    // SAFETY: `glFinish` matches `Finish`.
    let finish: Finish = unsafe { std::mem::transmute(com::proc(gl, c"glFinish").unwrap()) };
    let (w, h) = (64u32, 64u32);
    // SAFETY: The test WGL context is current on this thread.
    unsafe {
        clear_color(1.0, 0.0, 1.0, 1.0);
        clear(0x4000);
        // The top quarter (OpenGL's rows count from the bottom) blue.
        enable(0x0C11);
        scissor(0, 48, 64, 16);
        clear_color(0.0, 0.0, 1.0, 1.0);
        clear(0x4000);
        disable(0x0C11);
        finish();
    }
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);
    copy_only(dc);
    let p = capture::published().expect("published");
    let all = crate::sys::lock(&super::super::STATE.ctx);
    let cap = all
        .iter()
        .find(|c| c.dc == dc)
        .and_then(|c| c.capture.as_ref())
        .and_then(|c| c.as_ref())
        .expect("a capture");
    let ring = cap.ring.as_ref().unwrap();
    assert_eq!((ring.width, ring.height), (w, h), "the client area's size");
    let (other_raw, octx_raw) = capture::private_device(None).unwrap();
    // SAFETY: `private_device` returns owned `ID3D11Device` and `ID3D11DeviceContext` pointers.
    let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.unwrap();
    // SAFETY: `octx_raw` is an owned `ID3D11DeviceContext` pointer from `private_device`.
    let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.unwrap();
    let dev1 = other.query::<com::ID3D11Device1>().unwrap();
    let tex = com::D3d11Device1Ext::open_shared_texture_2d(&dev1, ring.handle(p.slot))
        .expect("OpenSharedResource1");
    let px =
        super::super::super::d3d11::read_pixels(other.as_raw(), octx.as_raw(), tex.as_raw(), w, h);
    assert_eq!(
        px[(w / 2) as usize] & 0x00ff_ffff,
        0x0000ff,
        "the top row is the top: blue"
    );
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff00ff,
        "magenta below"
    );
    drop(all);
    capture::configure(false, None, None);

    // Asked for pixels: read back, a frame later, into the pixel file, top row first.
    let (ring, dir) = capture::tests::session_ring_file();
    capture::configure_as(true, Some(&ring), None, None, true);
    let start = std::time::Instant::now();
    let p = loop {
        copy_only(dc);
        if let Some(p) = capture::published() {
            break p;
        }
        assert!(start.elapsed().as_secs() < 5, "read back within 5 s");
        std::thread::sleep(std::time::Duration::from_millis(2));
    };
    let bytes = capture::tests::pixel_slot(
        &dir.0,
        p.slot,
        peerparty_protocol::frame_ring::slot_bytes(w * 4, h).unwrap(),
        (w * h * 4) as usize,
    );
    let at = |x: u32, y: u32| &bytes[((y * w + x) * 4) as usize..((y * w + x) * 4 + 3) as usize];
    assert_eq!(
        at(w / 2, 0),
        &[0xff, 0, 0],
        "the top row is the top: blue (BGRA)"
    );
    assert_eq!(at(w / 2, h / 2), &[0xff, 0, 0xff], "magenta below");
    capture::configure(false, None, None);
    // SAFETY: Releases the test WGL context and DC created above.
    unsafe {
        make_current(0, 0);
        delete_ctx(game);
        windows_sys::Win32::Graphics::Gdi::ReleaseDC(win.0, dc as _);
    }
}

/// A swap's copy for the session, without the overlay (another test in this process
/// may have one attached, which would be drawn into the frame first).
fn copy_only(dc: usize) {
    let _ = super::super::swap_turn(dc, super::super::client_size(dc), None, true, false, false);
}

type MakeCurrent = unsafe extern "system" fn(usize, usize) -> i32;

fn make_current() -> MakeCurrent {
    // SAFETY: `wglMakeCurrent` matches `MakeCurrent`.
    unsafe { std::mem::transmute(com::proc(com::load("opengl32.dll"), c"wglMakeCurrent").unwrap()) }
}

/// A hidden window with pixel format `format` (0: a plain double-buffered RGBA one),
/// its device context, and a game context current on it.
fn gl_window(format: i32) -> Option<(com::HiddenWindow, usize, usize)> {
    let win = com::HiddenWindow::new()?;
    // SAFETY: `win.0` is a valid hidden window handle.
    let dc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(win.0) } as usize;
    let gdi = com::load("gdi32.dll");
    type Choose = unsafe extern "system" fn(usize, *const Pfd) -> i32;
    type Describe = unsafe extern "system" fn(usize, i32, u32, *mut Pfd) -> i32;
    type SetFormat = unsafe extern "system" fn(usize, i32, *const Pfd) -> i32;
    // SAFETY: `ChoosePixelFormat` matches `Choose`.
    let choose: Choose = unsafe { std::mem::transmute(com::proc(gdi, c"ChoosePixelFormat")?) };
    // SAFETY: `DescribePixelFormat` matches `Describe`.
    let describe: Describe =
        unsafe { std::mem::transmute(com::proc(gdi, c"DescribePixelFormat")?) };
    // SAFETY: `SetPixelFormat` matches `SetFormat`.
    let set: SetFormat = unsafe { std::mem::transmute(com::proc(gdi, c"SetPixelFormat")?) };
    let mut pfd = Pfd {
        size: std::mem::size_of::<Pfd>() as u16,
        version: 1,
        flags: 0x4 | 0x20 | 0x1,
        pixel_type: 0,
        color_bits: 32,
        ..Default::default()
    };
    pfd.rest[14] = 24; // depth bits
    let format = if format != 0 {
        format
    } else {
        // SAFETY: `dc` is a valid window DC and `pfd` is initialized.
        unsafe { choose(dc, &pfd) }
    };
    if format <= 0 {
        return None;
    }
    // SAFETY: `dc` and `format` are valid and `pfd` is writable for `size_of::<Pfd>()`.
    unsafe { describe(dc, format, std::mem::size_of::<Pfd>() as u32, &mut pfd) };
    // SAFETY: `dc`, `format`, and `pfd` are valid.
    if unsafe { set(dc, format, &pfd) } == 0 {
        return None;
    }
    type Create = unsafe extern "system" fn(usize) -> usize;
    // SAFETY: `wglCreateContext` matches `Create`.
    let create: Create =
        unsafe { std::mem::transmute(com::proc(com::load("opengl32.dll"), c"wglCreateContext")?) };
    // SAFETY: `dc` has a pixel format set.
    let ctx = unsafe { create(dc) };
    // SAFETY: `ctx` is checked non-zero before `wglMakeCurrent`.
    (ctx != 0 && unsafe { make_current()(dc, ctx) } != 0).then_some((win, dc, ctx))
}

/// Clears the back buffer magenta with its top quarter blue (OpenGL's rows count from
/// the bottom), the game's context current.
fn paint(w: i32, h: i32) {
    let gl = com::load("opengl32.dll");
    type ClearColor = unsafe extern "system" fn(f32, f32, f32, f32);
    type Clear = unsafe extern "system" fn(u32);
    type Scissor = unsafe extern "system" fn(i32, i32, i32, i32);
    type Enable = unsafe extern "system" fn(u32);
    type Finish = unsafe extern "system" fn();
    // SAFETY: `glClearColor` matches `ClearColor`.
    let clear_color: ClearColor =
        unsafe { std::mem::transmute(com::proc(gl, c"glClearColor").unwrap()) };
    // SAFETY: `glClear` matches `Clear`.
    let clear: Clear = unsafe { std::mem::transmute(com::proc(gl, c"glClear").unwrap()) };
    // SAFETY: `glScissor` matches `Scissor`.
    let scissor: Scissor = unsafe { std::mem::transmute(com::proc(gl, c"glScissor").unwrap()) };
    // SAFETY: `glEnable` matches `Enable`.
    let enable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glEnable").unwrap()) };
    // SAFETY: `glDisable` matches `Enable`.
    let disable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glDisable").unwrap()) };
    // SAFETY: `glFinish` matches `Finish`.
    let finish: Finish = unsafe { std::mem::transmute(com::proc(gl, c"glFinish").unwrap()) };
    // SAFETY: The caller ensures a WGL context is current on this thread.
    unsafe {
        clear_color(1.0, 0.0, 1.0, 1.0);
        clear(0x4000);
        enable(0x0C11);
        scissor(0, h * 3 / 4, w, h / 4);
        clear_color(0.0, 0.0, 1.0, 1.0);
        clear(0x4000);
        disable(0x0C11);
        finish();
    }
}

/// A back buffer with 4 samples a pixel (skipped where the driver has no such pixel
/// format or can't share textures): it can't be resolved by the flipping blit, so it's
/// resolved first; the frame arrives whole and top row first.
#[test]
fn multisampled_opengl_frames_are_resolved_first() {
    let _turn = capture::tests::scoped_capture_test();
    let Some((_plain, _, _)) = gl_window(0) else {
        return;
    };
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    // SAFETY: `wglGetProcAddress` matches `GetProc`.
    let get: GetProc = unsafe {
        std::mem::transmute(com::proc(com::load("opengl32.dll"), c"wglGetProcAddress").unwrap())
    };
    // SAFETY: Passing a static NUL-terminated C string to `wglGetProcAddress`.
    let p = unsafe { get(c"wglChoosePixelFormatARB".as_ptr().cast()) };
    if p <= 3 || p == usize::MAX || super::fns().is_none() {
        eprintln!("no wglChoosePixelFormatARB or no WGL_NV_DX_interop2: skipped");
        // SAFETY: Clears the current WGL context on this thread.
        unsafe { make_current()(0, 0) };
        return;
    }
    type ChooseArb =
        unsafe extern "system" fn(usize, *const i32, *const f32, u32, *mut i32, *mut u32) -> i32;
    // SAFETY: `p` is a valid non-sentinel `wglChoosePixelFormatARB` pointer.
    let choose: ChooseArb = unsafe { std::mem::transmute(p) };
    // Window, OpenGL, double-buffered, RGBA, 32 colour bits, 8 alpha, 24 depth, 4 samples.
    let attribs = [
        0x2001, 1, 0x2010, 1, 0x2011, 1, 0x2013, 0x202B, 0x2014, 32, 0x201B, 8, 0x2022, 24, 0x2041,
        1, 0x2042, 4, 0,
    ];
    let probe = com::HiddenWindow::new().unwrap();
    // SAFETY: `probe.0` is a valid hidden window handle.
    let pdc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(probe.0) } as usize;
    let (mut format, mut n) = (0i32, 0u32);
    // SAFETY: `attribs` is zero-terminated and `format`/`n` are valid out-pointers.
    let chose = unsafe {
        choose(
            pdc,
            attribs.as_ptr(),
            std::ptr::null(),
            1,
            &mut format,
            &mut n,
        )
    };
    if chose == 0 || n == 0 {
        eprintln!("no multisampled pixel format: skipped");
        // SAFETY: Clears the current WGL context on this thread.
        unsafe { make_current()(0, 0) };
        return;
    }
    let Some((win, dc, _game)) = gl_window(format) else {
        panic!("a multisampled window")
    };
    let (w, h) = (64u32, 64u32);
    paint(w as i32, h as i32);
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);
    copy_only(dc);
    let p = capture::published().expect("published");
    let all = crate::sys::lock(&super::super::STATE.ctx);
    let cap = all
        .iter()
        .find(|c| c.hwnd == win.0 as usize)
        .and_then(|c| c.capture.as_ref())
        .and_then(|c| c.as_ref())
        .expect("shared textures");
    assert!(
        cap.resolve.is_some(),
        "resolved through a texture of its own"
    );
    let handle = cap.ring.as_ref().unwrap().handle(p.slot);
    drop(all);
    let (other_raw, octx_raw) = capture::private_device(None).unwrap();
    // SAFETY: `private_device` returns owned `ID3D11Device` and `ID3D11DeviceContext` pointers.
    let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.unwrap();
    // SAFETY: `octx_raw` is an owned `ID3D11DeviceContext` pointer from `private_device`.
    let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.unwrap();
    let dev1 = other.query::<com::ID3D11Device1>().unwrap();
    let tex =
        com::D3d11Device1Ext::open_shared_texture_2d(&dev1, handle).expect("OpenSharedResource1");
    let px =
        super::super::super::d3d11::read_pixels(other.as_raw(), octx.as_raw(), tex.as_raw(), w, h);
    assert_eq!(
        px[(w / 2) as usize] & 0x00ff_ffff,
        0x0000ff,
        "the top row is the top: blue"
    );
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff00ff,
        "magenta below"
    );
    capture::configure(false, None, None);
    // SAFETY: Clears the current WGL context on this thread.
    unsafe { make_current()(0, 0) };
}

/// PeerParty's context is the window's, whatever device context a swap comes with, and
/// goes when the window does.
#[test]
fn opengl_contexts_follow_windows() {
    let _turn = capture::tests::scoped_capture_test();
    let Some((a, dc_a, _)) = gl_window(0) else {
        return;
    };
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);
    let hwnd_a = a.0 as usize;
    let of = |hwnd: usize| {
        crate::sys::lock(&super::super::STATE.ctx)
            .iter()
            .filter(|c| c.hwnd == hwnd)
            .count()
    };
    copy_only(dc_a);
    // SAFETY: `a.0` is a valid hidden window handle.
    let dc_a2 = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(a.0) } as usize;
    copy_only(dc_a2);
    assert_eq!(of(hwnd_a), 1, "one context for the window");
    assert!(
        crate::sys::lock(&super::super::STATE.ctx)
            .iter()
            .any(|c| c.hwnd == hwnd_a && c.dc == dc_a2),
        "made current on the latest device context"
    );
    let Some((b, dc_b, _)) = gl_window(0) else {
        panic!("a second window")
    };
    drop(a);
    copy_only(dc_b);
    assert_eq!(of(hwnd_a), 0, "the gone window's context went");
    assert_eq!(of(b.0 as usize), 1);
    capture::configure(false, None, None);
    // SAFETY: Clears the current WGL context on this thread.
    unsafe { make_current()(0, 0) };
}

/// Forces the staging `CopyResource` fallback path even on drivers that support
/// direct NT-shared interop, verifying both capture paths deliver identical pixels
/// into the published D3D11 ring slot.
#[test]
fn opengl_staging_fallback_reaches_a_d3d11_device() {
    let _turn = capture::tests::scoped_capture_test();
    let Some((win, dc, _game)) = gl_window(0) else {
        return;
    };
    if super::fns().is_none() {
        eprintln!("no WGL_NV_DX_interop2: skipped");
        // SAFETY: Clears the current WGL context on this thread.
        unsafe { make_current()(0, 0) };
        return;
    }
    let (w, h) = (64u32, 64u32);
    paint(w as i32, h as i32);
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);
    // First capture creates the context & GlCapture (default direct-or-fallback path).
    copy_only(dc);
    {
        let mut all = crate::sys::lock(&super::super::STATE.ctx);
        let cap = all
            .iter_mut()
            .find(|c| c.hwnd == win.0 as usize)
            .and_then(|c| c.capture.as_mut())
            .and_then(|c| c.as_mut())
            .expect("a capture");
        cap.force_staging = true;
        cap.made_for = (0, 0, 0);
    }
    // Re-paint and capture through the forced staging CopyResource fallback.
    paint(w as i32, h as i32);
    copy_only(dc);
    let p = capture::published().expect("published");
    let all = crate::sys::lock(&super::super::STATE.ctx);
    let cap = all
        .iter()
        .find(|c| c.hwnd == win.0 as usize)
        .and_then(|c| c.capture.as_ref())
        .and_then(|c| c.as_ref())
        .expect("a capture");
    assert!(
        matches!(cap.target, Some(super::Target::Staging { .. })),
        "forced staging fallback active"
    );
    let ring = cap.ring.as_ref().unwrap();
    assert_eq!(
        p.generation, ring.generation,
        "published from the staging ring"
    );
    let handle = ring.handle(p.slot);
    drop(all);
    let (other_raw, octx_raw) = capture::private_device(None).unwrap();
    // SAFETY: `private_device` returns owned `ID3D11Device` and `ID3D11DeviceContext` pointers.
    let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.unwrap();
    // SAFETY: `octx_raw` is an owned `ID3D11DeviceContext` pointer from `private_device`.
    let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.unwrap();
    let dev1 = other.query::<com::ID3D11Device1>().unwrap();
    let tex =
        com::D3d11Device1Ext::open_shared_texture_2d(&dev1, handle).expect("OpenSharedResource1");
    let px =
        super::super::super::d3d11::read_pixels(other.as_raw(), octx.as_raw(), tex.as_raw(), w, h);
    assert_eq!(
        px[(w / 2) as usize] & 0x00ff_ffff,
        0x0000ff,
        "staging top row is blue"
    );
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff00ff,
        "staging bottom is magenta"
    );
    capture::configure(false, None, None);
    // SAFETY: Clears the current WGL context on this thread.
    unsafe { make_current()(0, 0) };
}

#[test]
fn gl_capture_pick_or_outcome_fails_on_device_removal() {
    assert_eq!(
        super::GlCapture::pick_or_outcome(true, None),
        Err(super::CaptureOutcome::Failed)
    );
    assert_eq!(
        super::GlCapture::pick_or_outcome(true, Some(1)),
        Err(super::CaptureOutcome::Failed)
    );
    assert_eq!(
        super::GlCapture::pick_or_outcome(false, None),
        Err(super::CaptureOutcome::Skipped)
    );
    assert_eq!(super::GlCapture::pick_or_outcome(false, Some(2)), Ok(2));
}
