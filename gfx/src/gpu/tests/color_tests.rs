use super::*;

/// Each kind of frame drawn for each kind of display, on WARP: an HDR10 frame decoded
/// from PQ to scRGB nits (its BT.2020 red going out of BT.709's gamut, kept) or
/// tone-mapped to sRGB, an SDR frame at Windows' SDR white or as it is, and a float
/// (scRGB) frame as it is.
#[test]
fn hdr10_and_sdr_frames_on_hdr_and_sdr_displays() {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB};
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
            16,
            16,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    let (dev, ctx) = create_warp_device();

    let grey100 = pq(100.0);
    let sets = [
        shared_set(
            &dev,
            &ctx,
            24,
            [grey100, grey100, grey100, 1.0],
            COLOR_SPACE_HDR10,
        ),
        shared_set(&dev, &ctx, 24, [grey100, 0.0, 0.0, 1.0], COLOR_SPACE_HDR10),
        shared_set(
            &dev,
            &ctx,
            24,
            [pq(203.0), pq(203.0), pq(203.0), 1.0],
            COLOR_SPACE_HDR10,
        ),
        shared_set(&dev, &ctx, 87, [0.5, 0.5, 0.5, 1.0], COLOR_SPACE_SRGB),
        shared_set(&dev, &ctx, 10, [2.5, 2.5, 2.5, 1.0], COLOR_SPACE_SCRGB),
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
    let p = read_float(&r, &t, 16, 16, 8, 8);
    for c in &p[..3] {
        near(*c, 100.0 / 80.0, "100-nit grey");
    }
    let t = draw_for(&mut r, &sets, 10, hdr, 1);
    let p = read_float(&r, &t, 16, 16, 8, 8);
    near(p[0], 1.660_491 * 100.0 / 80.0, "BT.2020 red's red");
    near(
        p[1],
        -0.124_55 * 100.0 / 80.0,
        "BT.2020 red's green, out of gamut",
    );
    let t = draw_for(&mut r, &sets, 10, hdr, 3);
    near(
        read_float(&r, &t, 16, 16, 8, 8)[1],
        0.215_86 * 2.5,
        "SDR grey at SDR white",
    );
    let t = draw_for(&mut r, &sets, 10, hdr, 4);
    near(read_float(&r, &t, 16, 16, 8, 8)[2], 2.5, "scRGB as it is");

    // An SDR display (sRGB-encoded BGRA).
    let px = |r: &Renderer, t: &ComPtr<ID3D11Texture2D>| read(r, t, 16, 16)[8 * 16 + 8];
    let t = draw_for(&mut r, &sets, 87, Display::SDR, 2);
    let g = (px(&r, &t) >> 8) & 0xff;
    assert!(
        (242..=245).contains(&g),
        "203-nit grey rolled off just under white: {g}"
    );
    let t = draw_for(&mut r, &sets, 87, Display::SDR, 3);
    assert_eq!(px(&r, &t) & 0x00ff_ffff, 0x80_8080, "SDR as it is");
    let t = draw_for(&mut r, &sets, 87, Display::SDR, 0);
    let g = (px(&r, &t) >> 8) & 0xff;
    assert!(
        (183..=189).contains(&g),
        "100-nit grey, under the knee: {g}"
    );
    drop(t);

    drop(r);
    drop((sets, ctx, dev));
    // SAFETY: Destroys the temporary test window created above.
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
    // SAFETY: Creating a temporary hidden popup test window using the built-in STATIC class.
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
    let desc = Texture2dDesc {
        width: 16,
        height: 16,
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
    let t = r.dev.create_texture_2d(&desc, None).expect("target tex");
    let rtv = r.dev.create_render_target_view(&t).expect("target rtv");
    // Simulate an injected OSD (such as RTSS) leaving scissor + cull + zero write mask
    // dirty on the D3D11 context before `draw`: `draw` must rebind its own state.
    let mut bad_blend_desc = [0u32; 2 + 8 * 8];
    bad_blend_desc[9] = 0; // RenderTargetWriteMask = 0 (blocks all writes)
    let bad_raster_desc: [u32; 10] = [3, 3, 0, 0, 0, 0, 1, 1, 0, 0]; // CULL_BACK + ScissorEnable = TRUE
    let bad_blend = r
        .dev
        .create_blend_state(&bad_blend_desc)
        .expect("bad blend");
    let bad_raster = r
        .dev
        .create_rasterizer_state(&bad_raster_desc)
        .expect("bad raster");
    let empty_scissor = [0i32; 4];
    r.ctx.om_set_blend_state(Some(&bad_blend), &[0.0; 4], 0);
    r.ctx.rs_set_state(Some(&bad_raster));
    r.ctx.rs_set_scissor_rect(Some(&empty_scissor));

    assert_eq!(
        r.draw(&rtv, std::slice::from_mut(&mut pane), &[Some((1, 0))]),
        vec![(0, 1)]
    );
    assert_eq!(
        read(&r, &t, 16, 16)[8 * 16 + 8] & 0x00ff_ffff,
        0xff0000,
        "red from slot 1 even after dirty D3D11 state"
    );
    drop((bad_raster, bad_blend, rtv, t));
    drop(pane);
    drop(r);
    drop(s);
    // SAFETY: Destroys the temporary test window created above.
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
    // SAFETY: Creating a temporary hidden popup test window using the built-in STATIC class.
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
    let (dev, ctx) = create_warp_device();

    // Linear 0.21586 hardware-encodes to sRGB 0.5 (0x80) when cleared via an _SRGB RTV.
    let sets = [
        shared_set(
            &dev,
            &ctx,
            29,
            [0.215_86, 0.215_86, 0.215_86, 1.0],
            COLOR_SPACE_SRGB,
        ),
        shared_set(
            &dev,
            &ctx,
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
        let px = read(&r, &t_sdr, 16, 16)[8 * 16 + 8];
        let g = (px >> 8) & 0xff;
        assert!(
            (126..=130).contains(&g),
            "{label} on SDR display: got {g:#x}, expected ~0x80"
        );

        // HDR display: linear sample scaled directly by sdr_white (no double srgb_decode).
        let t_hdr = draw_for(&mut r, &sets, 10, hdr, idx);
        let p = read_float(&r, &t_hdr, 16, 16, 8, 8);
        near(p[1], 0.215_86 * 2.5, label);
    }

    drop(r);
    drop((sets, ctx, dev));
    // SAFETY: Destroys the temporary test window created above.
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
    // SAFETY: Creating a temporary hidden popup test window using the built-in STATIC class.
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
    let desc = Texture2dDesc {
        width: 32,
        height: 32,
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
    let target = r.dev.create_texture_2d(&desc, None).expect("target");
    let rtv = r.dev.create_render_target_view(&target).expect("rtv");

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
    r.draw(&rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))]);
    let plain = read(&r, &target, 32, 32);

    // Draw with CAS ON.
    pane.draw.sharpen = true;
    r.draw(&rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))]);
    let sharp = read(&r, &target, 32, 32);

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

    drop((rtv, target, pane));
    drop(r);
    drop(s);
    // SAFETY: Destroys the temporary test window created above.
    unsafe { DestroyWindow(hwnd) };
    let _ = std::fs::remove_dir_all(&dir);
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
