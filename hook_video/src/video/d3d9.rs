//! Direct3D 9 games: `IDirect3DDevice9::Present` (slot 17) and, for 9Ex devices,
//! `PresentEx` (121), found through a throwaway device on a hidden window. The frame is
//! a dynamic A8R8G8B8 texture drawn as a pre-transformed quad with premultiplied alpha
//! blending, inside a state block that puts every render, texture-stage and sampler
//! state back (and render target 0, which state blocks don't keep). `Reset` / `ResetEx`
//! (16 / 132) drop the texture first, as Direct3D 9 requires of default-pool resources.
//!
//! In a split-screen pane, a device created or reset fullscreen is created or reset
//! windowed (`IDirect3D9::CreateDevice` 16, `IDirect3D9Ex::CreateDeviceEx` 20): see
//! fullscreen.rs. Its display modes there read as the pane's size (d3d9modes.rs), so a
//! fullscreen device made windowed is the pane's size too.
//!
//! When the session's window draws the copy's frames, each present's back buffer is
//! copied for it too, overlay and all (d3d9capture.rs). Under DXVK (Proton's Direct3D 9,
//! or `PEERPARTY_DXVK` on Windows) the Vulkan hooks see the same frames last and handle
//! both (`super::lower_layer_presents`).
//!
//! Slots are from d3d9.h, IDirect3DDevice9 in declaration order.

use peerparty_base::com::{ComPtr, ComRef};
use peerparty_base::sync::traced::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "d3d9_com.rs"]
mod d3d9_com;
#[path = "d3d9capture.rs"]
mod d3d9capture;
#[path = "d3d9modes.rs"]
mod d3d9modes;
pub use d3d9capture::redirect;

use super::com::{self, HiddenWindow};
use super::frame;
use crate::log;
use crate::sys::detour::{Armed, DetourSlot};
use crate::sys::lock_order::{LockLevel, lock_ordered};
use d3d9_com::{
    Direct3D9ExExt, Direct3D9Ext, Direct3DDevice9Ext, Direct3DStateBlock9Ext, Direct3DSurface9Ext,
    Direct3DSwapChain9Ext, Direct3DTexture9Ext, IDirect3D9, IDirect3D9Ex, IDirect3DDevice9,
    IDirect3DStateBlock9, IDirect3DSurface9, IDirect3DSwapChain9, IDirect3DTexture9, Viewport9,
};

type Present = unsafe extern "system" fn(usize, usize, usize, usize, usize) -> i32;
type PresentEx = unsafe extern "system" fn(usize, usize, usize, usize, usize, u32) -> i32;
type Reset = unsafe extern "system" fn(usize, usize) -> i32;
type ResetEx = unsafe extern "system" fn(usize, usize, usize) -> i32;
type CreateDevice = unsafe extern "system" fn(
    usize,
    u32,
    u32,
    usize,
    u32,
    *mut PresentParameters,
    *mut usize,
) -> i32;
type CreateDeviceEx = unsafe extern "system" fn(
    usize,
    u32,
    u32,
    usize,
    u32,
    *mut PresentParameters,
    usize,
    *mut usize,
) -> i32;

type SwapPresent = unsafe extern "system" fn(usize, usize, usize, usize, usize, u32) -> i32;

/// Armed Direct3D 9 device and factory detours (`DetourSlot`, write-once during install,
/// lock-free on read).
struct D3d9Hooks {
    present: DetourSlot<Present>,
    /// A 9Ex device's own Present and Reset, when they aren't the plain device's.
    present_9ex: DetourSlot<Present>,
    reset_9ex: DetourSlot<Reset>,
    present_ex: DetourSlot<PresentEx>,
    reset: DetourSlot<Reset>,
    reset_ex: DetourSlot<ResetEx>,
    /// `IDirect3DSwapChain9::Present` (slot 3): some games present through the device's
    /// swap chain rather than the device.
    swap_present: DetourSlot<SwapPresent>,
    create: DetourSlot<CreateDevice>,
    /// IDirect3D9Ex's own CreateDevice, when it isn't IDirect3D9's.
    create_9ex: DetourSlot<CreateDevice>,
    create_ex: DetourSlot<CreateDeviceEx>,
}

impl D3d9Hooks {
    const fn new() -> Self {
        Self {
            present: DetourSlot::new(),
            present_9ex: DetourSlot::new(),
            reset_9ex: DetourSlot::new(),
            present_ex: DetourSlot::new(),
            reset: DetourSlot::new(),
            reset_ex: DetourSlot::new(),
            swap_present: DetourSlot::new(),
            create: DetourSlot::new(),
            create_9ex: DetourSlot::new(),
            create_ex: DetourSlot::new(),
        }
    }
}

struct Tex {
    // Drop order: state block, then texture, then device.
    sb: ComPtr<IDirect3DStateBlock9>,
    tex: ComPtr<IDirect3DTexture9>,
    device: ComPtr<IDirect3DDevice9>,
    size: (u32, u32),
    seq: Option<u32>,
}

/// Consolidated Direct3D 9 overlay texture and device-loss state.
///
/// Lock discipline:
/// - `tex` (`video.d3d9.tex`) is a leaf `traced::Mutex` tracked at `LockLevel::Video`;
///   COM `Release` on `drop_texture` happens after dropping the lock.
/// - `has_tex` (`Acquire`/`Release`) mirrors `tex.is_some()` so steady-state frames with
///   no overlay skip locking `tex`.
/// - `device_lost` and `split_hooked` are lock-free `AtomicBool`s (`Acquire`/`Release`).
struct D3d9State {
    tex: Mutex<Option<Tex>>,
    has_tex: AtomicBool,
    /// True after `Present` returns `D3DERR_DEVICELOST` / `D3DERR_DEVICENOTRESET` until a
    /// `Reset` or `Present` succeeds again.
    device_lost: AtomicBool,
    /// True once the split-screen-only `IDirect3D9` hooks (`CreateDevice*` and `d3d9modes`)
    /// have been installed.
    split_hooked: AtomicBool,
    /// True once swap chain 0 (or `IDirect3DDevice9::Present`/`PresentEx`) has presented,
    /// so secondary `IDirect3DSwapChain9` fallback presents don't double-present.
    implicit_presented: AtomicBool,
}

impl D3d9State {
    const fn new() -> Self {
        Self {
            tex: Mutex::new("video.d3d9.tex", None),
            has_tex: AtomicBool::new(false),
            device_lost: AtomicBool::new(false),
            split_hooked: AtomicBool::new(false),
            implicit_presented: AtomicBool::new(false),
        }
    }
}

static HOOKS: D3d9Hooks = D3d9Hooks::new();
static STATE: D3d9State = D3d9State::new();

const E_FAIL: i32 = 0x8000_4005_u32 as i32;
const D3DERR_DEVICELOST: i32 = 0x8876_0868_u32 as i32;
const D3DERR_DEVICENOTRESET: i32 = 0x8876_0869_u32 as i32;

fn is_device_lost(hr: i32) -> bool {
    matches!(hr, D3DERR_DEVICELOST | D3DERR_DEVICENOTRESET)
}

/// Computes the next `(device_lost, should_release_resources)` transition after a
/// Direct3D 9 `Present` call returns `hr`.
fn device_lost_after_present(was_lost: bool, hr: i32) -> (bool, bool) {
    if is_device_lost(hr) {
        (true, true)
    } else if hr >= 0 && was_lost {
        (false, false)
    } else {
        (was_lost, false)
    }
}

/// Whether an `IDirect3DSwapChain9::Present` call should drive overlay/capture: always
/// for swap chain 0 (the implicit swap chain), or as a fallback for a secondary swap
/// chain when swap chain 0 has never presented.
fn should_present_swapchain(is_implicit: bool, implicit_has_presented: bool) -> bool {
    is_implicit || !implicit_has_presented
}

fn wants_split_hooks() -> bool {
    crate::window::wants_hooks() || super::capture::wanted()
}

#[repr(C)]
struct PresentParameters {
    width: u32,
    height: u32,
    format: u32,
    count: u32,
    multisample: u32,
    quality: u32,
    swap_effect: u32,
    window: usize,
    windowed: i32,
    auto_depth: i32,
    depth_format: u32,
    flags: u32,
    refresh: u32,
    interval: u32,
}

/// D3DCREATE_FPU_PRESERVE | D3DCREATE_SOFTWARE_VERTEXPROCESSING | D3DCREATE_NOWINDOWCHANGES:
/// the throwaway device may run on the game's thread (before its first Direct3DCreate9 in
/// split screen) or mid-session behind an active exclusive-fullscreen D3D9 device, so it
/// must never switch the calling thread's x87 FPU to 24-bit single precision or let
/// Direct3D 9 touch window/focus state.
const THROWAWAY_BEHAVIOR: u32 = 0x02 | 0x20 | 0x0800;

/// Probe device types in order: `D3DDEVTYPE_NULLREF` (4) first so mid-session vtable
/// discovery never opens a second WDDM `HAL` device behind an active exclusive-fullscreen
/// device, falling back to `D3DDEVTYPE_HAL` (1) only if a wrapper/driver rejects `NULLREF`.
const THROWAWAY_DEVTYPES: [u32; 2] = [4, 1];

/// Saves and restores the calling thread's x87 FPU control word around throwaway D3D9
/// device creation on x86, in case a driver or wrapper alters FPU precision despite
/// `D3DCREATE_FPU_PRESERVE`.
#[cfg(target_arch = "x86")]
struct FpuGuard(u16);

#[cfg(target_arch = "x86")]
impl FpuGuard {
    fn enter() -> Self {
        let mut cw: u16 = 0;
        unsafe {
            core::arch::asm!("fnstcw [{}]", in(reg) &mut cw, options(nostack, preserves_flags))
        };
        Self(cw)
    }
}

#[cfg(target_arch = "x86")]
impl Drop for FpuGuard {
    fn drop(&mut self) {
        unsafe {
            core::arch::asm!("fldcw [{}]", in(reg) &self.0, options(nostack, preserves_flags))
        };
    }
}

pub fn install() -> bool {
    let m = com::module("d3d9.dll");
    if m.is_null() {
        return false;
    }
    let _early = d3d9capture::enter_early();
    #[cfg(target_arch = "x86")]
    let _fpu = FpuGuard::enter();
    let Some(win) = HiddenWindow::new() else {
        return false;
    };
    let pp = PresentParameters {
        width: 64,
        height: 64,
        format: 0,
        count: 1,
        multisample: 0,
        quality: 0,
        swap_effect: 1, // DISCARD
        window: win.0 as usize,
        windowed: 1,
        auto_depth: 0,
        depth_format: 0,
        flags: 0,
        refresh: 0,
        interval: 0x8000_0000, // IMMEDIATE
    };
    let want_split = wants_split_hooks();
    let mut addrs: Vec<(usize, &str)> = Vec::new();
    let mut modes = 0;
    if let Some(f) = com::proc(m, c"Direct3DCreate9") {
        let create: unsafe extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(f) };
        if let Some(d3d) = unsafe { ComPtr::<IDirect3D9>::from_raw(create(32)) } {
            if let Some(dev) = THROWAWAY_DEVTYPES.into_iter().find_map(|kind| {
                d3d.create_device(0, kind, win.0 as usize, THROWAWAY_BEHAVIOR, &pp)
            }) {
                addrs.push((com::slot(dev.as_raw(), 17), "Present"));
                addrs.push((com::slot(dev.as_raw(), 16), "Reset"));
                // IDirect3DDevice9::GetSwapChain (14): its Present (slot 3).
                if let Some(sc) = dev.get_swap_chain(0) {
                    addrs.push((com::slot(sc.as_raw(), 3), "SwapChain Present"));
                }
            }
            if want_split {
                addrs.push((com::slot(d3d.as_raw(), 16), "CreateDevice"));
                modes += d3d9modes::install(d3d.as_raw(), false);
            }
        }
    }
    if let Some(f) = com::proc(m, c"Direct3DCreate9Ex") {
        let create: unsafe extern "system" fn(u32, *mut usize) -> i32 =
            unsafe { std::mem::transmute(f) };
        let mut d3d_raw = 0usize;
        if unsafe { create(32, &mut d3d_raw) } >= 0
            && let Some(d3d) = (unsafe { ComPtr::<IDirect3D9Ex>::from_raw(d3d_raw) })
        {
            if let Some(dev) = THROWAWAY_DEVTYPES.into_iter().find_map(|kind| {
                d3d.create_device_ex(0, kind, win.0 as usize, THROWAWAY_BEHAVIOR, &pp, 0)
            }) {
                // Usually the plain device's functions; when not, hooked as their own.
                for (slot, plain, own) in [
                    (17, "Present", "Present (9Ex)"),
                    (16, "Reset", "Reset (9Ex)"),
                ] {
                    let a = com::slot(dev.as_raw(), slot);
                    let seen = addrs.iter().any(|(x, l)| *x == a && *l == plain);
                    addrs.push((
                        a,
                        if seen || !addrs.iter().any(|(_, l)| *l == plain) {
                            plain
                        } else {
                            own
                        },
                    ));
                }
                addrs.push((com::slot(dev.as_raw(), 121), "PresentEx"));
                addrs.push((com::slot(dev.as_raw(), 132), "ResetEx"));
            }
            if want_split {
                let create = com::slot(d3d.as_raw(), 16);
                if !addrs
                    .iter()
                    .any(|(a, l)| *a == create && *l == "CreateDevice")
                {
                    addrs.push((create, "CreateDevice (9Ex)"));
                }
                addrs.push((com::slot(d3d.as_raw(), 20), "CreateDeviceEx"));
                modes += d3d9modes::install(d3d.as_raw(), true);
            }
        }
    }
    drop(win);
    let mut n = 0;
    for (addr, label) in addrs {
        n += match label {
            "Present" => arm_slot(&HOOKS.present, addr, present_hook as Present, label),
            "Present (9Ex)" => {
                arm_slot(&HOOKS.present_9ex, addr, present_9ex_hook as Present, label)
            }
            "SwapChain Present" => arm_slot(
                &HOOKS.swap_present,
                addr,
                swap_present_hook as SwapPresent,
                label,
            ),
            "PresentEx" => arm_slot(&HOOKS.present_ex, addr, present_ex_hook as PresentEx, label),
            "Reset" => arm_slot(&HOOKS.reset, addr, reset_hook as Reset, label),
            "Reset (9Ex)" => arm_slot(&HOOKS.reset_9ex, addr, reset_9ex_hook as Reset, label),
            "ResetEx" => arm_slot(&HOOKS.reset_ex, addr, reset_ex_hook as ResetEx, label),
            "CreateDevice" => arm_slot(&HOOKS.create, addr, create_hook as CreateDevice, label),
            "CreateDevice (9Ex)" => arm_slot(
                &HOOKS.create_9ex,
                addr,
                create_9ex_hook as CreateDevice,
                label,
            ),
            _ => arm_slot(
                &HOOKS.create_ex,
                addr,
                create_ex_hook as CreateDeviceEx,
                label,
            ),
        };
    }
    if want_split {
        STATE.split_hooked.store(true, Ordering::Release);
    }
    if modes > 0 {
        log!(
            "video: Direct3D 9's display-mode and adapter calls hooked ({modes}): in a split-screen pane they answer the pane's size and single monitor"
        );
    }
    d3d9capture::mark_early_done();
    n > 0
}

/// Installs the split-screen-only `IDirect3D9` hooks (`CreateDevice*` and display-mode
/// spoofing) if `install()` originally ran in single-instance mode and split screen
/// began later (`window::attach_late`). Needs no throwaway device or window.
pub(super) fn install_split_hooks() {
    if STATE.split_hooked.swap(true, Ordering::AcqRel) {
        return;
    }
    let m = com::module("d3d9.dll");
    if m.is_null() {
        return;
    }
    let _early = d3d9capture::enter_early();
    let mut addrs: Vec<(usize, &str)> = Vec::new();
    let mut modes = 0;
    if let Some(f) = com::proc(m, c"Direct3DCreate9") {
        let create: unsafe extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(f) };
        if let Some(d3d) = unsafe { ComPtr::<IDirect3D9>::from_raw(create(32)) } {
            addrs.push((com::slot(d3d.as_raw(), 16), "CreateDevice"));
            modes += d3d9modes::install(d3d.as_raw(), false);
        }
    }
    if let Some(f) = com::proc(m, c"Direct3DCreate9Ex") {
        let create: unsafe extern "system" fn(u32, *mut usize) -> i32 =
            unsafe { std::mem::transmute(f) };
        let mut d3d_raw = 0usize;
        if unsafe { create(32, &mut d3d_raw) } >= 0
            && let Some(d3d) = (unsafe { ComPtr::<IDirect3D9Ex>::from_raw(d3d_raw) })
        {
            let create = com::slot(d3d.as_raw(), 16);
            if !addrs
                .iter()
                .any(|(a, l)| *a == create && *l == "CreateDevice")
            {
                addrs.push((create, "CreateDevice (9Ex)"));
            }
            addrs.push((com::slot(d3d.as_raw(), 20), "CreateDeviceEx"));
            modes += d3d9modes::install(d3d.as_raw(), true);
        }
    }
    for (addr, label) in addrs {
        match label {
            "CreateDevice" => {
                arm_slot(&HOOKS.create, addr, create_hook as CreateDevice, label);
            }
            "CreateDevice (9Ex)" => {
                arm_slot(
                    &HOOKS.create_9ex,
                    addr,
                    create_9ex_hook as CreateDevice,
                    label,
                );
            }
            _ => {
                arm_slot(
                    &HOOKS.create_ex,
                    addr,
                    create_ex_hook as CreateDeviceEx,
                    label,
                );
            }
        }
    }
    if modes > 0 {
        log!(
            "video: Direct3D 9's display-mode and adapter calls hooked ({modes}): in a split-screen pane they answer the pane's size and single monitor"
        );
    }
}

pub(super) fn arm_slot<T>(slot: &DetourSlot<T>, addr: usize, detour: T, label: &str) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if addr == 0 || slot.is_armed() {
        return 0;
    }
    usize::from(slot.try_arm_at(addr, detour, "present", label, true) == Armed::Hooked)
}

fn drop_texture() {
    STATE.has_tex.store(false, Ordering::Release);
    let tex = lock_ordered(&STATE.tex, LockLevel::Video, "video.d3d9.tex").take();
    drop(tex);
}

fn valid_locked_pitch(bits: *const u8, pitch: i32, width: u32) -> Option<usize> {
    if bits.is_null() || pitch <= 0 {
        return None;
    }
    let row_bytes = (width as usize).checked_mul(4)?;
    let pitch = pitch as usize;
    (pitch >= row_bytes).then_some(pitch)
}

fn texture(
    device: &ComPtr<IDirect3DDevice9>,
    w: u32,
    h: u32,
) -> Option<(ComPtr<IDirect3DTexture9>, ComPtr<IDirect3DStateBlock9>)> {
    let mut g = lock_ordered(&STATE.tex, LockLevel::Video, "video.d3d9.tex");
    if g.as_ref()
        .is_some_and(|t| t.device.as_raw() != device.as_raw() || t.size != (w, h))
    {
        g.take();
    }
    if g.is_none() {
        // CreateTexture: 1 level, DYNAMIC, A8R8G8B8, DEFAULT pool.
        let tex = device.create_texture((w, h), 1, 0x200, 21, 0, None)?;
        // CreateStateBlock(D3DSBT_ALL) once per device/size, reused via Capture() each frame.
        let sb = device.create_state_block(1)?;
        *g = Some(Tex {
            sb,
            tex,
            device: device.clone(),
            size: (w, h),
            seq: None,
        });
        STATE.has_tex.store(true, Ordering::Release);
    }
    let t = g.as_mut()?;
    let f = frame()?;
    // Read again, the frame may have changed size since `draw` sized the texture:
    // copied into this one, it would write past the locked surface.
    // The frame read whole before the lock: a DISCARD lock left unwritten would be drawn.
    if t.seq != Some(f.seq)
        && !f.writing()
        && (f.w, f.h) == t.size
        && let Some(px) = f.stable()
    {
        // IDirect3DTexture9::LockRect / UnlockRect are slots 19 / 20; D3DLOCK_DISCARD.
        if let Some(lr) = t.tex.lock_rect(0, 0x2000) {
            let copied = if let Some(pitch) = valid_locked_pitch(lr.bits, lr.pitch, f.w) {
                unsafe { f.write_rows(&px, lr.bits, pitch) };
                true
            } else {
                false
            };
            t.tex.unlock_rect(0);
            if copied {
                t.seq = Some(f.seq);
            }
        }
    }
    t.seq.map(|_| (t.tex.clone(), t.sb.clone()))
}

fn device_hwnd(device: &ComPtr<IDirect3DDevice9>, wnd: usize) -> usize {
    if wnd != 0 {
        return wnd;
    }
    device
        .get_creation_parameters()
        .map_or(0, |cp| cp.focus_window)
}

/// Gets back buffer 0 from a secondary swap chain (`IDirect3DSwapChain9::GetBackBuffer`,
/// slot 5) when presenting through one, else from the device's implicit swap chain 0.
fn back_buffer(
    device: &ComPtr<IDirect3DDevice9>,
    secondary: Option<&ComPtr<IDirect3DSwapChain9>>,
) -> Option<ComPtr<IDirect3DSurface9>> {
    if let Some(sc) = secondary
        && let Some(back) = com::com_call_ptr_opt!(sc.as_raw(), 5, (0u32 => u32, 0u32 => u32))
    {
        return Some(back);
    }
    device.get_back_buffer(0, 0, 0)
}

/// The first back buffer's size, as the game's viewport (`super::report_viewport`).
fn report_size(
    device: &ComPtr<IDirect3DDevice9>,
    wnd: usize,
    secondary: Option<&ComPtr<IDirect3DSwapChain9>>,
) {
    let Some(back) = back_buffer(device, secondary) else {
        return;
    };
    let desc = back.get_desc().unwrap_or_default();
    drop(back);
    let hwnd = device_hwnd(device, wnd);
    if super::fullscreen::has_pending_resize() {
        super::fullscreen::note_swapchain_present(device.as_raw(), desc.width, desc.height, hwnd);
    }
    super::report_viewport(desc.width, desc.height, hwnd, "d3d9");
}

fn draw(
    device: &ComPtr<IDirect3DDevice9>,
    wnd: usize,
    secondary: Option<&ComPtr<IDirect3DSwapChain9>>,
) {
    let Some(f) = frame() else {
        // Don't keep a D3DPOOL_DEFAULT texture + state block + device ref alive when
        // no overlay/toast is showing: exclusive-fullscreen D3D9 devices lose their
        // device on Alt+Tab, and holding default-pool resources across Reset fails it.
        if STATE.has_tex.load(Ordering::Acquire) {
            drop_texture();
        }
        return;
    };
    let Some((tex, sb)) = texture(device, f.w, f.h) else {
        return;
    };
    // IDirect3DStateBlock9::Capture is slot 4 (reuses cached state block without allocating).
    if sb.capture() < 0 {
        return;
    }
    let old_rt = device.get_render_target(0);
    if let Some(back) = back_buffer(device, secondary) {
        let desc = back.get_desc().unwrap_or_default();
        super::report_viewport(desc.width, desc.height, device_hwnd(device, wnd), "d3d9");
        let (w, h) = (desc.width as f32, desc.height as f32);
        device.set_render_target(0, &back);
        // The whole back buffer (SetRenderTarget resets the viewport, but a game's own may
        // be restored by drivers that don't): IDirect3DDevice9::SetViewport is slot 47.
        let vp = Viewport9 {
            x: 0,
            y: 0,
            w: desc.width,
            h: desc.height,
            min_z: 0.0,
            max_z: 1.0,
        };
        device.set_viewport(&vp);
        if device.begin_scene() >= 0 {
            for (state, value) in [
                (7u32, 0u32),
                (27, 1),
                (19, 2),
                (20, 6),
                (171, 1),
                (22, 1),
                (137, 0),
                (15, 0),
                (28, 0),
                (52, 0),
                (174, 0),
                (168, 0xf),
                (194, 0),
                (206, 0),
                (8, 3),
            ] {
                device.set_render_state(state, value);
            }
            device.clear_pixel_shader();
            device.clear_vertex_shader();
            device.set_fvf(0x004 | 0x100); // XYZRHW | TEX1
            device.set_texture(0, &tex);
            for (stage, kind, value) in [
                (0u32, 1u32, 2u32),
                (0, 2, 2),
                (0, 4, 2),
                (0, 5, 2),
                (1, 1, 1),
                (1, 4, 1),
            ] {
                device.set_texture_stage_state(stage, kind, value);
            }
            for (kind, value) in [(5u32, 1u32), (6, 1), (1, 3), (2, 3), (11, 0)] {
                device.set_sampler_state(0, kind, value);
            }
            let q = |x: f32, y: f32, u: f32, v: f32| [x - 0.5, y - 0.5, 0.0, 1.0, u, v];
            let quad = [
                q(0.0, 0.0, 0.0, 0.0),
                q(w, 0.0, 1.0, 0.0),
                q(0.0, h, 0.0, 1.0),
                q(w, h, 1.0, 1.0),
            ];
            device.draw_primitive_up(5, 2, &quad, 24);
            device.end_scene();
            super::drew("Direct3D 9");
        }
    }
    // Restore the game's render target before applying the state block: in D3D9,
    // SetRenderTarget resets the device's viewport and scissor rect to the surface's
    // dimensions, so calling it after Apply clobbered the viewport Apply just restored.
    if let Some(old_rt) = old_rt {
        device.set_render_target(0, &old_rt);
    }
    // IDirect3DStateBlock9::Apply is slot 5 (`sb` and `tex` release via RAII).
    sb.apply();
}

thread_local! {
    /// Inside a present hook already (PresentEx may run Present's code): draw once.
    static IN_PRESENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread is currently inside a Direct3D 9 present hook (e.g. D3D9On12
/// presenting through an internal DXGI swap chain, which DXGI hooks must pass through).
pub(super) fn in_present() -> bool {
    IN_PRESENT.with(|p| p.get())
}

fn presenting(dev: usize, wnd: usize, real: impl FnOnce() -> i32) -> i32 {
    STATE.implicit_presented.store(true, Ordering::Release);
    presenting_swap(dev, wnd, None, real)
}

fn presenting_swap(
    dev: usize,
    wnd: usize,
    secondary: Option<&ComPtr<IDirect3DSwapChain9>>,
    real: impl FnOnce() -> i32,
) -> i32 {
    let guard = super::FlagGuard::enter(&IN_PRESENT);
    let outer = guard.is_outer();
    let lost = STATE.device_lost.load(Ordering::Acquire);
    let split = wants_split_hooks();
    let dev_ref = unsafe { ComRef::<IDirect3DDevice9>::from_raw(dev) };
    if outer
        && !lost
        && (split || super::fullscreen::has_pending_resize())
        && let Some(dev_ref) = dev_ref.as_ref()
    {
        // The size it presents at, to the session (only sent when it changes), as the
        // other APIs do: the pane is fitted to it. In single-instance play with no
        // overlay showing, avoid touching the device's back buffer every frame (`draw`
        // still reports the viewport whenever an overlay frame is active).
        let _ = std::panic::catch_unwind(|| report_size(dev_ref, wnd, secondary));
    }
    // Drawn with Vulkan underneath (DXVK): drawn into and copied there.
    let lower = outer
        && !lost
        && super::lower_layer_presents(|| dev_ref.as_ref().map_or(wnd, |d| device_hwnd(d, wnd)));
    if lower {
        d3d9capture::lower_layer_took_over();
    }
    if outer && !lost && !lower {
        let hwnd = dev_ref.as_ref().map_or(wnd, |d| device_hwnd(d, wnd));
        super::note_higher_layer_present(hwnd, "d3d9");
        super::presented();
        if let Some(dev_ref) = dev_ref.as_ref() {
            let _ = std::panic::catch_unwind(|| draw(dev_ref, wnd, secondary));
        }
        // After the overlay: the session shows the frame as the window would.
        if super::capture::enabled() {
            let _ = std::panic::catch_unwind(|| d3d9capture::capture(dev));
        }
    }
    let hr = real();
    drop(guard);
    if outer {
        let (now_lost, release_resources) = device_lost_after_present(lost, hr);
        if now_lost != lost {
            STATE.device_lost.store(now_lost, Ordering::Release);
        }
        if release_resources {
            if STATE.has_tex.load(Ordering::Acquire) {
                drop_texture();
            }
            d3d9capture::release_all();
        }
        if !lower && !lost {
            super::capture::pace();
        }
        let _ = std::panic::catch_unwind(super::source::tick_present);
    }
    // S_PRESENT_OCCLUDED (9Ex): a split-screen copy's window is behind the session's, and
    // is answered as shown so it keeps drawing.
    if hr == 0x0876_0868 && crate::window::in_pane() {
        0
    } else {
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present_hook(dev: usize, src: usize, dst: usize, wnd: usize, dirty: usize) -> i32 {
        presenting(dev, wnd, || {
            HOOKS.present.call_or(E_FAIL, |h| unsafe { h.call(dev, src, dst, wnd, dirty) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present_9ex_hook(dev: usize, src: usize, dst: usize, wnd: usize, dirty: usize) -> i32 {
        presenting(dev, wnd, || {
            HOOKS.present_9ex.call_or(E_FAIL, |h| unsafe { h.call(dev, src, dst, wnd, dirty) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present_ex_hook(dev: usize, src: usize, dst: usize, wnd: usize, dirty: usize, flags: u32) -> i32 {
        presenting(dev, wnd, || {
            HOOKS.present_ex.call_or(E_FAIL, |h| unsafe { h.call(dev, src, dst, wnd, dirty, flags) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// A present through a Direct3D 9 swap chain: drawn and copied as the device's own
    /// when it is swap chain 0 (implicit), or as a fallback for a secondary swap chain
    /// when swap chain 0 has never presented.
    unsafe extern "system" fn swap_present_hook(sc: usize, src: usize, dst: usize, wnd: usize, dirty: usize, flags: u32) -> i32 {
        let real = || {
            HOOKS.swap_present.call_or(E_FAIL, |h| unsafe { h.call(sc, src, dst, wnd, dirty, flags) })
        };
        if IN_PRESENT.with(|p| p.get())
            || (!wants_split_hooks() && !STATE.has_tex.load(Ordering::Acquire) && !STATE.device_lost.load(Ordering::Acquire) && frame().is_none())
        {
            return real();
        }
        let Some(sc_ref) = (unsafe { ComRef::<IDirect3DSwapChain9>::from_raw(sc) }) else {
            return real();
        };
        let Some(dev) = sc_ref.get_device() else {
            return real();
        };
        let implicit = dev
            .get_swap_chain(0)
            .is_some_and(|first| first.as_raw() == sc);
        if implicit {
            STATE.implicit_presented.store(true, Ordering::Release);
        }
        if should_present_swapchain(implicit, STATE.implicit_presented.load(Ordering::Acquire)) {
            let secondary = (!implicit).then_some(&*sc_ref);
            presenting_swap(dev.as_raw(), wnd, secondary, real)
        } else {
            real()
        }
    }
}

fn finish_d3d9_reset(dev: usize, want_fs: bool, hr: i32) -> i32 {
    if hr >= 0 {
        STATE.device_lost.store(false, Ordering::Release);
        STATE.implicit_presented.store(false, Ordering::Release);
        super::fullscreen::note_d3d9_fullscreen(dev, want_fs);
        if crate::window::in_pane() {
            crate::window::sync_window_size();
        }
    }
    hr
}

/// A device made or reset with buffers of the size in `pp` for window `hwnd` (the
/// device window's, else `pp`'s, else the game's): video/fullscreen.rs `note_requested`.
fn note_size(dev: usize, pp: *const PresentParameters, hwnd: usize, hr: i32) {
    if hr < 0 || pp.is_null() {
        return;
    }
    let (w, h, own) = unsafe { ((*pp).width, (*pp).height, (*pp).window) };
    let wnd = if own != 0 {
        own
    } else if hwnd != 0 {
        hwnd
    } else {
        crate::window::game_window()
    };
    if w > 0 && h > 0 {
        super::fullscreen::note_requested(dev, w, h, wnd, "Direct3D 9");
    } else {
        super::fullscreen::cancel_pending_resize(dev);
    }
}

fn finish_d3d9_create(out: *mut usize, want_fs: bool, hr: i32) -> i32 {
    if hr >= 0 && !out.is_null() {
        let dev = unsafe { *out };
        if dev != 0 {
            STATE.implicit_presented.store(false, Ordering::Release);
            super::fullscreen::note_d3d9_fullscreen(dev, want_fs);
        }
    }
    hr
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn reset_hook(dev: usize, pp: usize) -> i32 {
        drop_texture();
        d3d9capture::release_all();
        let mut want_fs = false;
        let hr = windowed(pp as *mut PresentParameters, |w| {
            want_fs = w;
            HOOKS.reset.call_or(E_FAIL, |h| unsafe { h.call(dev, pp) })
        });
        note_size(dev, pp as *const PresentParameters, 0, hr);
        finish_d3d9_reset(dev, want_fs, hr)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn reset_9ex_hook(dev: usize, pp: usize) -> i32 {
        drop_texture();
        d3d9capture::release_all();
        let mut want_fs = false;
        let hr = windowed(pp as *mut PresentParameters, |w| {
            want_fs = w;
            HOOKS.reset_9ex.call_or(E_FAIL, |h| unsafe { h.call(dev, pp) })
        });
        note_size(dev, pp as *const PresentParameters, 0, hr);
        finish_d3d9_reset(dev, want_fs, hr)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn reset_ex_hook(dev: usize, pp: usize, mode: usize) -> i32 {
        drop_texture();
        d3d9capture::release_all();
        let mut want_fs = false;
        let hr = windowed(pp as *mut PresentParameters, |w| {
            want_fs = w;
            HOOKS.reset_ex.call_or(E_FAIL, |h| unsafe { h.call(dev, pp, if w { 0 } else { mode }) })
        });
        note_size(dev, pp as *const PresentParameters, 0, hr);
        finish_d3d9_reset(dev, want_fs, hr)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_hook(d3d: usize, adapter: u32, kind: u32, hwnd: usize, flags: u32, pp: *mut PresentParameters, out: *mut usize) -> i32 {
        let mut want_fs = false;
        let hr = windowed(pp, |w| {
            want_fs = w;
            HOOKS.create.call_or(E_FAIL, |h| unsafe { h.call(d3d, adapter, kind, hwnd, flags, pp, out) })
        });
        note_size(if out.is_null() || hr < 0 { 0 } else { unsafe { *out } }, pp, hwnd, hr);
        finish_d3d9_create(out, want_fs, hr)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_9ex_hook(d3d: usize, adapter: u32, kind: u32, hwnd: usize, flags: u32, pp: *mut PresentParameters, out: *mut usize) -> i32 {
        let mut want_fs = false;
        let hr = windowed(pp, |w| {
            want_fs = w;
            HOOKS.create_9ex.call_or(E_FAIL, |h| unsafe { h.call(d3d, adapter, kind, hwnd, flags, pp, out) })
        });
        note_size(if out.is_null() || hr < 0 { 0 } else { unsafe { *out } }, pp, hwnd, hr);
        finish_d3d9_create(out, want_fs, hr)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_ex_hook(d3d: usize, adapter: u32, kind: u32, hwnd: usize, flags: u32, pp: *mut PresentParameters, mode: usize, out: *mut usize) -> i32 {
        // A windowed device takes no fullscreen display mode.
        let mut want_fs = false;
        let hr = windowed(pp, |w| {
            want_fs = w;
            HOOKS.create_ex.call_or(E_FAIL, |h| unsafe {
                h.call(d3d, adapter, kind, hwnd, flags, pp, if w { 0 } else { mode }, out)
            })
        });
        note_size(if out.is_null() || hr < 0 { 0 } else { unsafe { *out } }, pp, hwnd, hr);
        finish_d3d9_create(out, want_fs, hr)
    }
}

/// Runs `call` with a fullscreen device's parameters made windowed while this copy is
/// in a pane (`call` is told whether they were) and with `D3DPRESENT_INTERVAL_IMMEDIATE`
/// while compositor capture is active (so the hidden window never double-VSyncs behind
/// the compositor), then puts the game's own values back so it still sees what it asked for.
fn windowed(pp: *mut PresentParameters, call: impl FnOnce(bool) -> i32) -> i32 {
    if pp.is_null() {
        return call(false);
    }
    let game = unsafe { (*pp).clone_values() };
    let want_fs = super::fullscreen::keep_windowed() && game.windowed == 0;
    let uncap = super::capture::wanted();
    if !want_fs && (!uncap || game.interval == D3DPRESENT_INTERVAL_IMMEDIATE) {
        return call(false);
    }
    if want_fs {
        super::fullscreen::told("Direct3D 9");
    }
    let mut fixed = if want_fs { windowed_values(game) } else { game };
    if uncap && fixed.interval != D3DPRESENT_INTERVAL_IMMEDIATE {
        fixed.interval = D3DPRESENT_INTERVAL_IMMEDIATE;
        crate::log_throttled!(1, |_| {
            log!(
                "video: Direct3D 9 hidden window uses D3DPRESENT_INTERVAL_IMMEDIATE (was {:#x}) so it doesn't double-VSync behind the compositor",
                game.interval
            );
        });
    }
    if want_fs && (fixed.interval, fixed.format) != (game.interval, game.format) {
        log!(
            "present: the game's fullscreen Direct3D 9 device asked for present interval {:#x} and back buffer format {}; windowed takes {:#x} and {}",
            game.interval,
            game.format,
            fixed.interval,
            fixed.format
        );
    }
    unsafe { (*pp).set_values(fixed) };
    let hr = call(want_fs);
    unsafe { (*pp).set_values(game) };
    hr
}

const D3DPRESENT_INTERVAL_IMMEDIATE: u32 = 0x8000_0000;

/// What `windowed` changes of a device's parameters.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Values {
    windowed: i32,
    refresh: u32,
    interval: u32,
    format: u32,
}

impl PresentParameters {
    fn clone_values(&self) -> Values {
        Values {
            windowed: self.windowed,
            refresh: self.refresh,
            interval: self.interval,
            format: self.format,
        }
    }

    fn set_values(&mut self, v: Values) {
        self.windowed = v.windowed;
        self.refresh = v.refresh;
        self.interval = v.interval;
        self.format = v.format;
    }
}

/// A fullscreen device's values made legal for a windowed one: windowed, no refresh
/// rate, a present interval of at most one (D3DPRESENT_INTERVAL_TWO/THREE/FOUR are
/// fullscreen only: the call fails), and a 16-bit back buffer (fullscreen only too) left
/// to the desktop's format.
fn windowed_values(v: Values) -> Values {
    // D3DPRESENT_INTERVAL_TWO, THREE, FOUR.
    let interval = if matches!(v.interval, 2 | 4 | 8) {
        1
    } else {
        v.interval
    };
    // D3DFMT_R5G6B5, X1R5G5B5, A1R5G5B5, A4R4G4B4, X4R4G4B4 -> D3DFMT_UNKNOWN.
    let format = if matches!(v.format, 23 | 24 | 25 | 26 | 30) {
        0
    } else {
        v.format
    };
    Values {
        windowed: 1,
        refresh: 0,
        interval,
        format,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_only_values_are_made_windowed() {
        let v = windowed_values(Values {
            windowed: 0,
            refresh: 144,
            interval: 2,
            format: 23,
        });
        assert_eq!(
            v,
            Values {
                windowed: 1,
                refresh: 0,
                interval: 1,
                format: 0
            }
        );
        let v = windowed_values(Values {
            windowed: 0,
            refresh: 60,
            interval: 0x8000_0000,
            format: 22,
        });
        assert_eq!(
            (v.interval, v.format),
            (0x8000_0000, 22),
            "immediate and X8R8G8B8 stay"
        );
    }

    #[test]
    fn throwaway_behavior_sets_fpu_preserve() {
        assert_ne!(
            THROWAWAY_BEHAVIOR & 0x02,
            0,
            "D3DCREATE_FPU_PRESERVE must be set"
        );
        assert_ne!(
            THROWAWAY_BEHAVIOR & 0x20,
            0,
            "D3DCREATE_SOFTWARE_VERTEXPROCESSING must be set"
        );
        assert_ne!(
            THROWAWAY_BEHAVIOR & 0x0800,
            0,
            "D3DCREATE_NOWINDOWCHANGES must be set"
        );
        assert_eq!(THROWAWAY_DEVTYPES, [4, 1], "probe with NULLREF before HAL");
    }

    #[test]
    fn device_lost_hresults_are_detected() {
        assert!(is_device_lost(D3DERR_DEVICELOST));
        assert!(is_device_lost(D3DERR_DEVICENOTRESET));
        assert!(!is_device_lost(0));
        assert!(!is_device_lost(0x0876_0868)); // S_PRESENT_OCCLUDED
    }

    #[test]
    fn device_lost_state_transitions_on_present() {
        // Normal present stays healthy without releasing resources.
        assert_eq!(device_lost_after_present(false, 0), (false, false));
        // Device lost triggers lost state and resource release.
        assert_eq!(
            device_lost_after_present(false, D3DERR_DEVICELOST),
            (true, true)
        );
        // Repeated DEVICENOTRESET keeps lost state and ensures resources stay released.
        assert_eq!(
            device_lost_after_present(true, D3DERR_DEVICENOTRESET),
            (true, true)
        );
        // Non-lost error while already lost keeps lost state.
        assert_eq!(device_lost_after_present(true, -1), (true, false));
        // Successful present recovers from lost state.
        assert_eq!(device_lost_after_present(true, 0), (false, false));
    }

    #[test]
    fn valid_locked_pitch_rejects_null_negative_and_narrow_pitches() {
        let buf = [0u8; 64];
        assert_eq!(valid_locked_pitch(std::ptr::null(), 64, 8), None);
        assert_eq!(valid_locked_pitch(buf.as_ptr(), 0, 8), None);
        assert_eq!(valid_locked_pitch(buf.as_ptr(), -16, 8), None);
        assert_eq!(valid_locked_pitch(buf.as_ptr(), 28, 8), None);
        assert_eq!(valid_locked_pitch(buf.as_ptr(), 32, 8), Some(32));
        assert_eq!(valid_locked_pitch(buf.as_ptr(), 64, 8), Some(64));
    }

    #[test]
    fn secondary_swapchain_only_presents_before_implicit_swapchain() {
        assert!(should_present_swapchain(true, false));
        assert!(should_present_swapchain(true, true));
        assert!(should_present_swapchain(false, false));
        assert!(!should_present_swapchain(false, true));
    }

    #[cfg(target_arch = "x86")]
    #[test]
    fn fpu_guard_restores_x87_precision_control() {
        fn read_cw() -> u16 {
            let mut cw: u16 = 0;
            unsafe {
                core::arch::asm!("fnstcw [{}]", in(reg) &mut cw, options(nostack, preserves_flags))
            };
            cw
        }
        let before = read_cw();
        {
            let _guard = FpuGuard::enter();
            // Clear precision control bits (bits 8..=9 -> 00 = 24-bit single precision),
            // as Direct3D 9 CreateDevice does without D3DCREATE_FPU_PRESERVE.
            let single = before & !0x0300;
            unsafe {
                core::arch::asm!("fldcw [{}]", in(reg) &single, options(nostack, preserves_flags))
            };
            assert_eq!(read_cw() & 0x0300, 0);
        }
        assert_eq!(
            read_cw(),
            before,
            "FpuGuard must restore the calling thread's x87 control word"
        );
    }
}
