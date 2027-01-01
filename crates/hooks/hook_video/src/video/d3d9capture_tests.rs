use peerparty_base::com::IUnknown;
use windows_sys::Win32::Foundation::HANDLE;

use super::super::super::capture::{self as cap, tests as ct};
use super::super::d3d9_com::{D3D11Device1Ext, Direct3D9Ext, ID3D11Device1, IDirect3D9};
use super::*;

/// A windowed Direct3D 9 (or 9Ex) device of this PC's on a hidden window, its back
/// buffer (64x32) filled with `color`. None without a Direct3D 9 driver.
/// Returns `(win, d3d, dev)` so reverse-order local drop releases `dev`, then `d3d`, then `win`.
fn device(
    ex: bool,
    color: u32,
) -> Option<(
    com::HiddenWindow,
    ComPtr<IUnknown>,
    ComPtr<IDirect3DDevice9>,
)> {
    let m = com::load("d3d9.dll");
    let win = com::HiddenWindow::new()?;
    let pp = super::super::PresentParameters {
        width: 64,
        height: 32,
        format: 22, // X8R8G8B8
        count: 1,
        multisample: 0,
        quality: 0,
        swap_effect: 1,
        window: win.0 as usize,
        windowed: 1,
        auto_depth: 0,
        depth_format: 0,
        flags: 0,
        refresh: 0,
        interval: 0x8000_0000,
    };
    let (d3d, dev) = if ex {
        // SAFETY: `Direct3DCreate9Ex` export from `d3d9.dll` matches the declared ABI.
        let create: unsafe extern "system" fn(u32, *mut usize) -> i32 =
            unsafe { std::mem::transmute(com::proc(m, c"Direct3DCreate9Ex")?) };
        let mut d3d_raw = 0usize;
        // SAFETY: `create` writes an owning `IDirect3D9Ex*` into `d3d_raw` on `S_OK`.
        if unsafe { create(32, &mut d3d_raw) } < 0 {
            return None;
        }
        // SAFETY: `create` succeeded and transferred ownership of `d3d_raw`.
        let d3d = unsafe { ComPtr::<IDirect3D9Ex>::from_raw(d3d_raw) }?;
        let dev = d3d.create_device_ex(
            0,
            1,
            win.0 as usize,
            super::super::THROWAWAY_BEHAVIOR,
            &pp,
            0,
        )?;
        // SAFETY: `IDirect3D9Ex` inherits `IUnknown`; transferring ownership preserves refcount.
        let d3d = unsafe { ComPtr::<IUnknown>::from_raw(d3d.into_raw()) }?;
        (d3d, dev)
    } else {
        // SAFETY: `Direct3DCreate9` export from `d3d9.dll` matches the declared ABI.
        let create: unsafe extern "system" fn(u32) -> usize =
            unsafe { std::mem::transmute(com::proc(m, c"Direct3DCreate9")?) };
        // SAFETY: `Direct3DCreate9` returns an owning `IDirect3D9*` (or 0).
        let d3d = unsafe { ComPtr::<IDirect3D9>::from_raw(create(32)) }?;
        let dev = d3d.create_device(0, 1, win.0 as usize, super::super::THROWAWAY_BEHAVIOR, &pp)?;
        // SAFETY: `IDirect3D9` inherits `IUnknown`; transferring ownership preserves refcount.
        let d3d = unsafe { ComPtr::<IUnknown>::from_raw(d3d.into_raw()) }?;
        (d3d, dev)
    };
    if let Some(back) = dev.get_back_buffer(0, 0, 0) {
        dev.color_fill(&back, color);
    }
    Some((win, d3d, dev))
}

/// Captures `dev`'s frames until one is published. (Not presented: another test's
/// hooks would draw its overlay in.)
fn until_published(dev: &ComPtr<IDirect3DDevice9>) -> peerparty_protocol::frame_ring::Published {
    let start = std::time::Instant::now();
    loop {
        capture(dev.as_raw());
        if let Some(p) = cap::published() {
            return p;
        }
        assert!(
            start.elapsed().as_secs() < 5,
            "a frame published within 5 s"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The pixel at the middle of shared texture `handle` (64x32), opened on a Direct3D
/// 11 device of the adapter `luid`.
fn middle(handle: HANDLE, luid: Option<(u32, i32)>) -> u32 {
    let (other_raw, octx_raw) = private_device(luid).expect("a Direct3D 11 device");
    // SAFETY: `private_device` returns owning `ID3D11Device` and `ID3D11DeviceContext` pointers.
    let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.expect("d3d11 device");
    // SAFETY: `private_device` returns an owning `ID3D11DeviceContext` pointer.
    let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.expect("d3d11 ctx");
    let dev1 = other.query::<ID3D11Device1>().expect("ID3D11Device1");
    let tex = dev1
        .open_shared_resource_1(handle)
        .expect("OpenSharedResource1");
    let px = super::super::super::d3d11::read_pixels(
        other.as_raw(),
        octx.as_raw(),
        tex.as_raw(),
        64,
        32,
    );
    px[16 * 64 + 32] & 0x00ff_ffff
}

/// A 9Ex device's back buffer goes through a texture it shares with PeerParty's
/// device into a slot of the ring, without a CPU copy.
#[test]
fn d3d9ex_frames_are_shared() {
    let _turn = ct::scoped_capture_test();
    let Some((_win, _d3d, dev)) = device(true, 0xff00_ff00) else {
        eprintln!("no Direct3D 9Ex device: skipped");
        return;
    };
    // Wait for the initial ColorFill to retire before StretchRect reads the back
    // buffer; on software/WARP adapters a cross-device shared surface can otherwise
    // still read black on the very first published frame.
    wait_idle(&dev);
    let (_map, name) = ct::session_ring();
    cap::configure(true, Some(&name), None);
    let start = std::time::Instant::now();
    let got = loop {
        let p = until_published(&dev);
        let (handle, luid) = {
            let g = crate::sys::lock(&STATE.slot);
            let c = g.active.as_ref().unwrap();
            let Way::Shared { ring, .. } = &c.way else {
                panic!("a 9Ex device shares")
            };
            let wait = std::time::Instant::now();
            while ring.content_done() < p.ready && wait.elapsed().as_secs() < 5 {
                std::thread::yield_now();
            }
            assert!(
                ring.content_done() >= p.ready,
                "the content fence got there"
            );
            (ring.handle(p.slot), adapter_luid(&dev))
        };
        let px = middle(handle, luid);
        if px == 0x00ff00 || start.elapsed().as_secs() >= 5 {
            break px;
        }
        wait_idle(&dev);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(got, 0x00ff00, "green arrived");
    cap::configure(false, None, None);
    release_all();
}

/// A plain Direct3D 9 device's back buffer is read back and uploaded into a shared
/// texture; asked for pixels, it goes into the pixel file instead.
#[test]
fn plain_d3d9_frames_are_read_back() {
    let _turn = ct::scoped_capture_test();
    let Some((_win, _d3d, dev)) = device(false, 0xff00_00ff) else {
        eprintln!("no Direct3D 9 device: skipped");
        return;
    };
    wait_idle(&dev);
    let (_map, name) = ct::session_ring();
    cap::configure(true, Some(&name), None);
    let p = until_published(&dev);
    let handle = {
        let g = crate::sys::lock(&STATE.slot);
        let c = g.active.as_ref().unwrap();
        let Way::Readback { frames } = &c.way else {
            panic!("a plain device reads back")
        };
        frames
            .texture_handle(p.slot)
            .expect("uploaded to shared textures")
    };
    assert_eq!(middle(handle, None), 0x0000ff, "blue arrived");
    cap::configure(false, None, None);
    release_all();

    let (ring, dir) = ct::session_ring_file();
    cap::configure_as(true, Some(&ring), None, None, true);
    let p = until_published(&dev);
    assert_eq!(p.ready, 0, "pixels need no fence");
    let row = peerparty_protocol::frame_ring::slot_bytes(64 * 4, 32).unwrap();
    let px = ct::pixel_slot(&dir.0, p.slot, row, 64 * 32 * 4);
    let mid = (16 * 64 + 32) * 4;
    assert_eq!(
        &px[mid..mid + 3],
        &[0xff, 0, 0],
        "blue (BGRA) in the pixel file"
    );
    cap::configure(false, None, None);
    release_all();
}

/// A Direct3D 9On12 device's back buffer is copied directly on the GPU into a shared
/// D3D12 texture on the very first present (zero CPU readback, zero-frame lag).
#[test]
fn d3d9on12_frames_are_shared_same_frame() {
    let _turn = ct::scoped_capture_test();
    let m = com::load("d3d9.dll");
    let Some(win) = com::HiddenWindow::new() else {
        return;
    };
    let args = D3d9On12Args {
        enable_9on12: 1,
        d3d12_device: 0,
        queues: [0, 0],
        num_queues: 0,
        node_mask: 0,
    };
    let pp = super::super::PresentParameters {
        width: 64,
        height: 32,
        format: 22, // X8R8G8B8
        count: 1,
        multisample: 0,
        quality: 0,
        swap_effect: 1,
        window: win.0 as usize,
        windowed: 1,
        auto_depth: 0,
        depth_format: 0,
        flags: 0,
        refresh: 0,
        interval: 0x8000_0000,
    };
    let mut d3d_dev: Option<(ComPtr<IUnknown>, ComPtr<IDirect3DDevice9>)> = None;
    if let Some(p) = com::proc(m, c"Direct3DCreate9On12") {
        // SAFETY: `Direct3DCreate9On12` export matches `Create9On12`.
        let create: Create9On12 = unsafe { std::mem::transmute(p) };
        // SAFETY: `create` returns an owning `IDirect3D9*` (or 0).
        let d3d_opt = unsafe { ComPtr::<IDirect3D9>::from_raw(create(32, &args, 1)) };
        if let Some(d3d) = d3d_opt
            && let Some(dev) =
                d3d.create_device(0, 1, win.0 as usize, super::super::THROWAWAY_BEHAVIOR, &pp)
        {
            // SAFETY: `IDirect3D9` inherits `IUnknown`; transferring ownership preserves refcount.
            let d3d = unsafe { ComPtr::<IUnknown>::from_raw(d3d.into_raw()) };
            if let Some(d3d) = d3d {
                d3d_dev = Some((d3d, dev));
            }
        }
    }
    // Plain D3D9 CreateDevice can return D3DERR_NOTAVAILABLE on a non-interactive/locked
    // desktop, while Direct3DCreate9On12Ex still exercises the exact same IDirect3DDevice9On12 path.
    if d3d_dev.is_none()
        && let Some(p) = com::proc(m, c"Direct3DCreate9On12Ex")
    {
        type Create9On12Ex =
            unsafe extern "system" fn(u32, *const D3d9On12Args, u32, *mut usize) -> i32;
        // SAFETY: `Direct3DCreate9On12Ex` export matches `Create9On12Ex`.
        let create: Create9On12Ex = unsafe { std::mem::transmute(p) };
        let mut d3d_raw = 0usize;
        // SAFETY: `create` writes an owning `IDirect3D9Ex*` into `d3d_raw` on `S_OK`.
        let hr = unsafe { create(32, &args, 1, &mut d3d_raw) };
        if hr >= 0 {
            // SAFETY: `create` succeeded and transferred ownership of `d3d_raw`.
            let d3d_opt = unsafe { ComPtr::<IDirect3D9Ex>::from_raw(d3d_raw) };
            if let Some(d3d) = d3d_opt
                && let Some(dev) = d3d.create_device_ex(
                    0,
                    1,
                    win.0 as usize,
                    super::super::THROWAWAY_BEHAVIOR,
                    &pp,
                    0,
                )
            {
                // SAFETY: `IDirect3D9Ex` inherits `IUnknown`; transferring ownership preserves refcount.
                let d3d = unsafe { ComPtr::<IUnknown>::from_raw(d3d.into_raw()) };
                if let Some(d3d) = d3d {
                    d3d_dev = Some((d3d, dev));
                }
            }
        }
    }
    let Some((_d3d, dev)) = d3d_dev else {
        eprintln!("no Direct3D 9On12 device: skipped");
        return;
    };
    if let Some(back) = dev.get_back_buffer(0, 0, 0) {
        dev.color_fill(&back, 0xffff_8800);
    }

    let (_map, name) = ct::session_ring();
    cap::configure(true, Some(&name), None);
    // Single capture call must publish immediately (0-frame lag).
    capture(dev.as_raw());
    let pub_f = cap::published().expect("published on the very first capture");
    wait_idle(&dev);
    let handle = {
        let g = crate::sys::lock(&STATE.slot);
        let c = g.active.as_ref().unwrap();
        let Way::On12 { cap: c12, .. } = &c.way else {
            panic!("expected Way::On12")
        };
        c12.handle(pub_f.slot)
    };
    assert_eq!(
        middle(handle, None),
        0xff8800,
        "orange arrived via zero-copy D3D9On12"
    );
    cap::configure(false, None, None);
    release_all();
}

#[test]
fn dxvk_is_found_by_setting() {
    let arch = if cfg!(target_pointer_width = "64") {
        "x64"
    } else {
        "x32"
    };
    assert!(dxvk_dll("", None).is_empty());
    assert!(dxvk_dll("off", None).is_empty());
    assert!(
        dxvk_dll("1", None).is_empty(),
        "no PeerParty folder, nowhere to look"
    );
    let p = dxvk_dll(r"C:\dxvk-2.5", None);
    assert_eq!(
        p[0],
        std::path::Path::new(r"C:\dxvk-2.5")
            .join(arch)
            .join("d3d9.dll")
    );
    assert_eq!(p[1], std::path::Path::new(r"C:\dxvk-2.5").join("d3d9.dll"));
    let p = dxvk_dll(
        "on",
        Some(std::path::Path::new(r"C:\Users\a\AppData\Local\peerparty")),
    );
    assert_eq!(
        p[0],
        std::path::Path::new(r"C:\Users\a\AppData\Local")
            .join("peerparty")
            .join("dxvk")
            .join(arch)
            .join("d3d9.dll")
    );
}

#[test]
fn capture_slot_tracks_failed_keys_and_pitch_validation() {
    let mut slot = CaptureSlot::<D3d9Capture>::new();
    let k1 = CaptureKey {
        device: 0x1000,
        size: (1280, 720),
        pixels: false,
        epoch: 1,
    };
    let k2 = CaptureKey {
        size: (1920, 1080),
        ..k1
    };
    assert!(!slot.is_failed(k1));
    slot.mark_failed(k1);
    assert!(slot.is_failed(k1));
    assert!(!slot.is_failed(k2), "resize changes capture key");
    assert!(
        slot.clear_active_gen().is_none(),
        "empty slot returns None on clear"
    );
    assert!(
        !slot.is_failed(k1),
        "reset/clear drops transient failure suppression"
    );

    let buf = [0u8; 32];
    assert_eq!(
        super::super::valid_locked_pitch(std::ptr::null(), 32, 4),
        None
    );
    assert_eq!(super::super::valid_locked_pitch(buf.as_ptr(), 0, 4), None);
    assert_eq!(super::super::valid_locked_pitch(buf.as_ptr(), -4, 4), None);
    assert_eq!(super::super::valid_locked_pitch(buf.as_ptr(), 12, 4), None);
    assert_eq!(
        super::super::valid_locked_pitch(buf.as_ptr(), 16, 4),
        Some(16)
    );
}

#[test]
fn redirecting_guard_closes_has_early_redirect_window() {
    let _turn = ct::scoped_capture_test();
    let prev_done = STATE.early_done.swap(false, Ordering::AcqRel);
    let active_without_guard = (HOOKS.create9.get().is_some_and(|h| h.is_enabled())
        || HOOKS.create9ex.get().is_some_and(|h| h.is_enabled()))
        && STATE.system_d3d9.load(Ordering::Acquire) != 0;
    if !active_without_guard {
        assert!(!has_early_redirect());
    }
    let g1 = RedirectingGuard::enter();
    assert!(has_early_redirect());
    let g2 = RedirectingGuard::enter();
    drop(g1);
    assert!(
        has_early_redirect(),
        "nested redirecting guard stays active until the last exits"
    );
    drop(g2);
    if !active_without_guard {
        assert!(!has_early_redirect());
    }
    STATE.early_done.store(prev_done, Ordering::Release);
}

#[test]
fn early_redirect_active_requires_enabled_and_loaded_module() {
    assert!(!early_redirect_active(0, false, 0, false));
    assert!(!early_redirect_active(0, false, 0x1234_0000, false));
    assert!(
        !early_redirect_active(0, true, 0, false),
        "unloaded d3d9.dll must not defer ensure_hooks forever"
    );
    assert!(early_redirect_active(0, true, 0x1234_0000, false));
    assert!(early_redirect_active(1, false, 0, false));
    assert!(!early_redirect_active(1, true, 0x1234_0000, true));
}

#[test]
fn module_unloaded_clears_only_matching_system_d3d9() {
    let _turn = ct::scoped_capture_test();
    let prev = STATE.system_d3d9.swap(0x1234_0000, Ordering::AcqRel);
    module_unloaded(0);
    assert_eq!(STATE.system_d3d9.load(Ordering::Acquire), 0x1234_0000);
    module_unloaded(0xDEAD_0000);
    assert_eq!(STATE.system_d3d9.load(Ordering::Acquire), 0x1234_0000);
    module_unloaded(0x1234_0000);
    assert_eq!(STATE.system_d3d9.load(Ordering::Acquire), 0);
    STATE.system_d3d9.store(prev, Ordering::Release);
}
