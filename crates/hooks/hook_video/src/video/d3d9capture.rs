//! A Direct3D 9 game's frames for the session's window (capture.rs), copied at each
//! present after the overlay is drawn.
//!
//! - A 9Ex device can open a texture another device shares: two of them are made on a
//!   Direct3D 11 device of PeerParty's own on the game's adapter (legacy shared handles,
//!   which are all 9Ex opens), the back buffer is `StretchRect`ed into one, and once an
//!   event query says the game's GPU got there, PeerParty's device copies it into a free
//!   slot of its `D3d11Ring`. No CPU copy, one frame late.
//! - A plain Direct3D 9 device shares nothing: the back buffer is `StretchRect`ed into a
//!   render target and `GetRenderTargetData` queues its copy into system memory; once the
//!   query says that's done, the pixels are locked and handed to `CpuFrames` (uploaded to
//!   shared textures, or written to the session's pixel file). Two in flight, so the game
//!   never waits for a copy: a frame is skipped when both are.
//! - In pixel mode (`capture::pixels`, a game under Wine) every device reads back.
//!
//! Both copy into BGRA (A8R8G8B8): `StretchRect` converts the back buffer's format and
//! resolves a multisampled one.
//!
//! In a split-screen copy the game's Direct3DCreate9(Ex) are hooked when d3d9.dll loads
//! (`redirect`), so the Direct3D 9 hooks are in before its device is made. Plain
//! Direct3D 9 can also be drawn through DXVK instead (opt-in with `PEERPARTY_DXVK`): its
//! frames then come through Vulkan, with no copy on the CPU.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use peerparty_base::com::ComPtr;
#[cfg(test)]
use peerparty_base::com::ComRef;
use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, Texture2dDesc,
};

use super::super::capture::{D3d11Ring, D3d12Capture, Kind, private_device, typeless};
use super::super::pixels::CpuFrames;
use super::com;
#[cfg(test)]
use super::d3d9_com::back_buffer;
use super::d3d9_com::{
    D3D12DeviceExt, D3D12ResourceExt, Direct3D9ExExt, Direct3DDevice9Ext, Direct3DDevice9On12Ext,
    Direct3DQuery9Ext, Direct3DSurface9Ext, Direct3DTexture9Ext, DxgiResourceExt,
    ID3D12CommandQueue, IDXGIResource, IDirect3D9Ex, IDirect3DDevice9, IDirect3DDevice9Ex,
    IDirect3DDevice9On12, IDirect3DQuery9, IDirect3DSurface9, SurfaceDesc,
};
use crate::log;
use crate::sys::detour::DetourSlot;

use crate::video::E_FAIL;

const D3DFMT_A8R8G8B8: u32 = 21;
const DXGI_B8G8R8A8: u32 = 87;
const IN_FLIGHT: usize = 2;

enum InFlightOther {
    /// 9Ex: the shared texture on PeerParty's D3D11 device.
    Shared(ComPtr<ID3D11Texture2D>),
    /// Read back: the system-memory surface.
    Readback(ComPtr<IDirect3DSurface9>),
}

/// One copy in flight: the surface the back buffer went into (and, read back, the
/// system-memory one), its query, and whether it's waiting to be taken.
struct InFlight {
    // Drop order: query, then target surface, then other (shared texture or sysmem surface).
    query: ComPtr<IDirect3DQuery9>,
    target: ComPtr<IDirect3DSurface9>,
    other: InFlightOther,
    pending: bool,
    /// The order it was made in (the older of two goes first).
    order: u64,
}

enum Way {
    On12 {
        // Drop order: capture, then target surface, then command queue, then on12 interface.
        cap: D3d12Capture,
        target: ComPtr<IDirect3DSurface9>,
        queue: ComPtr<ID3D12CommandQueue>,
        on12: ComPtr<IDirect3DDevice9On12>,
    },
    Shared {
        // Drop order: ring, then private context, then private device.
        ring: D3d11Ring,
        _private_ctx: ComPtr<ID3D11DeviceContext>,
        _private_dev: ComPtr<ID3D11Device>,
    },
    Readback {
        frames: CpuFrames,
    },
}

/// One device's capture.
pub(super) struct D3d9Capture {
    // Drop order: copies before way (ring/private/on12) before device.
    copies: Vec<InFlight>,
    way: Way,
    device: ComPtr<IDirect3DDevice9>,
    size: (u32, u32),
    pixels: bool,
    /// The session's capture setup it was made for (`capture::epoch`).
    epoch: u64,
    next_order: u64,
}

// SAFETY: D3d9Capture is only accessed from the game's render thread under its mutex, and waits for GPU idle on drop.
unsafe impl Send for D3d9Capture {}

impl Drop for D3d9Capture {
    fn drop(&mut self) {
        if matches!(self.way, Way::On12 { .. }) {
            // 9On12 may still have the last StretchRect and its wait on our copy in
            // flight: tearing down under it makes the device's own release crash
            // inside d3d9on12.dll. Its GPU work ends first.
            wait_idle(&self.device);
        }
    }
}

/// Waits (at most 2 s) until `device`'s GPU work so far is done, through an event query.
fn wait_idle(device: &ComPtr<IDirect3DDevice9>) {
    // CreateQuery (118), D3DQUERYTYPE_EVENT.
    let Some(q) = device.create_query(8) else {
        return;
    };
    // IDirect3DQuery9::Issue (6) with D3DISSUE_END; GetData (7) with D3DGETDATA_FLUSH,
    // S_FALSE (1) while the GPU hasn't reached it.
    if q.issue(1) >= 0 {
        let start = std::time::Instant::now();
        let mut done = 0i32;
        let mut spins = 0u32;
        while q.get_data(Some(&mut done), 1) == 1
            && start.elapsed() < std::time::Duration::from_secs(2)
        {
            spins = spins.saturating_add(1);
            if spins <= 16 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

/// The adapter a 9Ex device renders on.
fn adapter_luid(device: &ComPtr<IDirect3DDevice9>) -> Option<(u32, i32)> {
    let ex = device.get_direct3d()?.query::<IDirect3D9Ex>()?;
    let adapter = device.get_creation_parameters().map_or(0, |cp| cp.adapter);
    ex.get_adapter_luid(adapter)
}

impl D3d9Capture {
    fn generation(&self) -> Option<u32> {
        match &self.way {
            Way::On12 { cap, .. } => Some(cap.generation),
            Way::Shared { ring, .. } => Some(ring.generation),
            Way::Readback { frames } => frames.generation(),
        }
    }

    /// Capture for `device` at `w x h` (the device AddRef'd here). None when nothing can
    /// be made for it.
    fn new(
        device: &ComPtr<IDirect3DDevice9>,
        w: u32,
        h: u32,
        replacing: Option<u32>,
    ) -> Option<D3d9Capture> {
        let pixels = super::super::capture::pixels();
        let epoch = super::super::capture::epoch();
        let is_ex = device.query::<IDirect3DDevice9Ex>().is_some();
        if !pixels {
            if let Some(on12) = Self::make_on12(device, w, h, epoch, replacing) {
                log!(
                    "video: Direct3D 9On12 at {w}x{h}: frames are copied directly on the GPU (zero CPU readback, zero-frame capture lag)"
                );
                return Some(on12);
            }
            if is_ex {
                if let Some(shared) = Self::make_shared(device, w, h, epoch, replacing) {
                    log!(
                        "video: Direct3D 9Ex at {w}x{h}: its frames are copied on the GPU into textures PeerParty's device shares"
                    );
                    return Some(shared);
                }
                log!(
                    "video: this Direct3D 9Ex device's frames can't be shared with PeerParty's device; they're read back instead"
                );
            }
        }
        let c = Self::make_readback(device, w, h, pixels, epoch, replacing);
        if c.is_some() {
            let why = if pixels {
                "the session takes pixels"
            } else if is_ex {
                "sharing failed"
            } else {
                "a plain Direct3D 9 device can't share textures"
            };
            log!(
                "video: Direct3D 9 at {w}x{h}: its frames are read back through system memory ({why})"
            );
        }
        c
    }

    /// Zero-copy GPU capture for a Direct3D 9On12 device: unwraps a 1x A8R8G8B8 render
    /// target surface to its underlying `ID3D12Resource` and copies on the same frame
    /// into shared D3D12 textures without touching system memory.
    fn make_on12(
        device: &ComPtr<IDirect3DDevice9>,
        w: u32,
        h: u32,
        epoch: u64,
        replacing: Option<u32>,
    ) -> Option<D3d9Capture> {
        let on12 = device.query::<IDirect3DDevice9On12>()?;
        let d12 = on12.get_d3d12_device()?;
        // D3D12_COMMAND_QUEUE_DESC: DIRECT (0), normal priority, no flags, node 0.
        let queue = d12.create_command_queue(&[0u32; 4])?;
        // CreateRenderTarget (28): 1x non-multisampled A8R8G8B8 surface (resolves MSAA + converts format on GPU).
        let target = device.create_render_target(w, h, D3DFMT_A8R8G8B8)?;
        // Probe unwrap once to confirm 9On12 resource interop and read the exact D3D12 format.
        let fmt = {
            let res12 = on12.unwrap_underlying_resource(&target, &queue)?;
            let desc = res12.get_desc();
            on12.return_underlying_resource(&target, None);
            typeless(if desc.format != 0 {
                desc.format
            } else {
                DXGI_B8G8R8A8
            })
        };
        let cap = D3d12Capture::new(d12.as_raw(), queue.as_raw(), w, h, fmt)?;
        drop(d12);
        cap.report_as(replacing, 0, "d3d9");
        Some(D3d9Capture {
            copies: Vec::new(),
            way: Way::On12 {
                cap,
                target,
                queue,
                on12,
            },
            device: device.clone(),
            size: (w, h),
            pixels: false,
            epoch,
            next_order: 0,
        })
    }

    /// Same-frame GPU copy for `Way::On12`: StretchRects `back` into `target`, unwraps it
    /// into D3D12, copies into a free shared texture slot, and returns ownership with the
    /// copy's GPU fence so D3D9On12 waits on the GPU without ever stalling the CPU.
    fn capture_on12(&mut self, back: &ComPtr<IDirect3DSurface9>) {
        let Way::On12 {
            cap,
            target,
            queue,
            on12,
        } = &mut self.way
        else {
            return;
        };
        // StretchRect (34): GPU-only resolve/format conversion into the unwrapped target.
        if self.device.stretch_rect(back, target, 0) < 0 {
            return;
        }
        let Some(res12) = on12.unwrap_underlying_resource(target, queue) else {
            return;
        };
        if let Some(val) = cap.capture_and_signal(res12.as_raw()) {
            let fence = cap.content_fence();
            on12.return_underlying_resource(target, Some((val, fence)));
        } else {
            on12.return_underlying_resource(target, None);
        }
    }

    fn make_shared(
        device: &ComPtr<IDirect3DDevice9>,
        w: u32,
        h: u32,
        epoch: u64,
        replacing: Option<u32>,
    ) -> Option<D3d9Capture> {
        let luid = adapter_luid(device);
        let (pdev_raw, pctx_raw) = private_device(luid)?;
        // SAFETY: `private_device` returns owning `ID3D11Device` and `ID3D11DeviceContext` pointers.
        let private_dev = unsafe { ComPtr::<ID3D11Device>::from_raw(pdev_raw) }?;
        // SAFETY: `private_device` returns an owning `ID3D11DeviceContext` pointer.
        let private_ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(pctx_raw) }?;
        let mut ring = D3d11Ring::new(
            private_dev.as_raw(),
            w,
            h,
            super::super::capture::typeless(DXGI_B8G8R8A8),
            0x08 | 0x20,
        )?;
        ring.color_space = 0;
        let mut copies = Vec::with_capacity(IN_FLIGHT);
        for _ in 0..IN_FLIGHT {
            copies.push(shared_copy(device, &private_dev, w, h)?);
        }
        ring.report_replacing(replacing, "d3d9");
        Some(D3d9Capture {
            copies,
            way: Way::Shared {
                ring,
                _private_ctx: private_ctx,
                _private_dev: private_dev,
            },
            device: device.clone(),
            size: (w, h),
            pixels: false,
            epoch,
            next_order: 0,
        })
    }

    fn make_readback(
        device: &ComPtr<IDirect3DDevice9>,
        w: u32,
        h: u32,
        pixels: bool,
        epoch: u64,
        replacing: Option<u32>,
    ) -> Option<D3d9Capture> {
        let mut copies = Vec::with_capacity(IN_FLIGHT);
        for _ in 0..IN_FLIGHT {
            // CreateRenderTarget (28), CreateOffscreenPlainSurface (36) in D3DPOOL_SYSTEMMEM,
            // CreateQuery (118) D3DQUERYTYPE_EVENT.
            let Some(target) = device.create_render_target(w, h, D3DFMT_A8R8G8B8) else {
                log!("video: no surfaces for reading this Direct3D 9 game's frames back");
                return None;
            };
            let Some(sys) = device.create_offscreen_plain_surface(w, h, D3DFMT_A8R8G8B8, 2) else {
                log!("video: no surfaces for reading this Direct3D 9 game's frames back");
                return None;
            };
            let Some(query) = device.create_query(8) else {
                log!("video: no surfaces for reading this Direct3D 9 game's frames back");
                return None;
            };
            copies.push(InFlight {
                query,
                target,
                other: InFlightOther::Readback(sys),
                pending: false,
                order: 0,
            });
        }
        let mut frames = CpuFrames::new(None, "d3d9");
        frames.set_replacing(replacing);
        Some(D3d9Capture {
            copies,
            way: Way::Readback { frames },
            device: device.clone(),
            size: (w, h),
            pixels,
            epoch,
            next_order: 0,
        })
    }

    /// Hands over the copies the game's GPU has finished, oldest first.
    fn collect(&mut self) {
        let mut order = [0usize; 4];
        let mut count = 0usize;
        for (i, copy) in self.copies.iter().take(order.len()).enumerate() {
            if let (true, Some(slot)) = (copy.pending, order.get_mut(count)) {
                *slot = i;
                count += 1;
            }
        }
        let Some(active) = order.get_mut(..count) else {
            return;
        };
        active.sort_by_key(|&i| self.copies.get(i).map_or(u64::MAX, |c| c.order));
        let (w, h) = self.size;
        for &i in active.iter() {
            let Some(c) = self.copies.get(i) else {
                continue;
            };
            // IDirect3DQuery9::GetData (7) with D3DGETDATA_FLUSH (1): S_OK once the GPU is
            // past it, flushing any queued command buffer under DXVK/Wine so readback slots
            // never stall pending.
            if c.query.get_data(None, 1) != 0 {
                break;
            }
            let taken = match (&mut self.way, &c.other) {
                (Way::On12 { .. }, _) => true,
                (Way::Shared { ring, .. }, InFlightOther::Shared(tex11)) => match ring.pick() {
                    Some(slot) => {
                        if let Some(dst) = ring.textures.get(slot) {
                            ring.ctx.copy_resource(dst, tex11);
                        }
                        ring.finish(slot);
                        true
                    }
                    None => false,
                },
                (Way::Readback { frames }, InFlightOther::Readback(sys)) => {
                    // IDirect3DSurface9::LockRect (13), D3DLOCK_READONLY; UnlockRect (14).
                    if let Some(lr) = sys.lock_rect(0x10) {
                        if let Some(pitch) = super::valid_locked_pitch(lr.bits, lr.pitch, w) {
                            let kind = Kind {
                                width: w,
                                height: h,
                                format: DXGI_B8G8R8A8,
                                color_space: 0,
                            };
                            // SAFETY: `sys.lock_rect` succeeded and `valid_locked_pitch` verified
                            // `lr.bits` is non-null and `pitch >= width * 4` for all `h` rows.
                            unsafe { frames.deliver(kind, lr.bits, pitch) };
                        }
                        sys.unlock_rect();
                    }
                    true
                }
                _ => true,
            };
            if !taken {
                break;
            }
            if let Some(c) = self.copies.get_mut(i) {
                c.pending = false;
            }
        }
    }

    fn is_device_removed(&self) -> bool {
        match &self.way {
            Way::On12 { cap, .. } => cap.is_device_removed(),
            Way::Shared { ring, .. } => ring.is_device_removed(),
            Way::Readback { .. } => false,
        }
    }

    /// Starts copying `back` (the back buffer about to be presented), if a copy is free.
    fn start(&mut self, back: &ComPtr<IDirect3DSurface9>) {
        let Some(c) = self.copies.iter_mut().find(|c| !c.pending) else {
            return;
        };
        let (w, h) = self.size;
        if let Way::Readback { frames } = &mut self.way
            && !frames.wants(Kind {
                width: w,
                height: h,
                format: DXGI_B8G8R8A8,
                color_space: 0,
            })
        {
            return;
        }
        // StretchRect (34): the whole surface, converted (and resolved), no filtering.
        if self.device.stretch_rect(back, &c.target, 0) < 0 {
            return;
        }
        // GetRenderTargetData (32) queues the copy into system memory.
        if let InFlightOther::Readback(sys) = &c.other
            && self.device.get_render_target_data(&c.target, sys) < 0
        {
            return;
        }
        // IDirect3DQuery9::Issue (6), D3DISSUE_END; GetData with D3DGETDATA_FLUSH sends it.
        c.query.issue(1);
        c.query.get_data(None, 1);
        self.next_order += 1;
        c.pending = true;
        c.order = self.next_order;
    }
}

/// A shared copy: a texture on PeerParty's device `pdev`, opened on the game's 9Ex
/// `device` (its level 0 the `StretchRect` target), and a query.
fn shared_copy(
    device: &ComPtr<IDirect3DDevice9>,
    pdev: &ComPtr<ID3D11Device>,
    w: u32,
    h: u32,
) -> Option<InFlight> {
    let desc = Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: DXGI_B8G8R8A8,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: 0x08 | 0x20,
        cpu_access: 0,
        misc: 0x2, // D3D11_RESOURCE_MISC_SHARED: a handle 9Ex can open
    };
    let tex11 = pdev.create_texture_2d(&desc, None).ok()?;
    let mut handle = tex11.query::<IDXGIResource>()?.get_shared_handle()?;
    // CreateTexture (23) with the handle opens it: render target, A8R8G8B8, DEFAULT pool.
    let tex9 = device.create_texture((w, h), 1, 1, D3DFMT_A8R8G8B8, 0, Some(&mut handle))?;
    let target = tex9.get_surface_level(0)?;
    drop(tex9);
    let query = device.create_query(8)?;
    Some(InFlight {
        query,
        target,
        other: InFlightOther::Shared(tex11),
        pending: false,
        order: 0,
    })
}

#[path = "d3d9capture_slot.rs"]
mod d3d9capture_slot;
use d3d9capture_slot::{CaptureKey, CaptureSlot};

fn key_matches_capture(key: CaptureKey, c: &D3d9Capture) -> bool {
    c.device.as_raw() == key.device
        && c.size == key.size
        && c.pixels == key.pixels
        && c.epoch == key.epoch
}

/// Armed Direct3D 9 entry-point detours (`DetourSlot`, write-once during `redirect`,
/// lock-free on read).
struct D3d9CaptureHooks {
    create9: DetourSlot<Create9>,
    create9ex: DetourSlot<Create9Ex>,
}

impl D3d9CaptureHooks {
    const fn new() -> Self {
        Self {
            create9: DetourSlot::new(),
            create9ex: DetourSlot::new(),
        }
    }
}

/// Consolidated Direct3D 9 capture, DXVK redirect, and D3D9On12 upgrade state.
///
/// Lock discipline: `slot` (`video.d3d9.capture`) is a leaf `traced::Mutex` released before
/// `D3d9Capture::new` (`private_device`), `collect`/`start` (`CpuFrames::deliver`), and drops.
struct D3d9CaptureState {
    slot: peerparty_base::sync::traced::Mutex<CaptureSlot<D3d9Capture>>,
    slot_cv: peerparty_base::sync::Condvar,
    /// Handle of system `d3d9.dll` for looking up `Direct3DCreate9On12`.
    system_d3d9: AtomicUsize,
    /// Where DXVK's d3d9.dll is, and the game's own d3d9.dll (set by `redirect`).
    dxvk_path: OnceLock<(std::path::PathBuf, usize)>,
    dxvk: OnceLock<Option<(usize, usize)>>,
    /// Number of threads currently inside `redirect()`, closing the window before
    /// `HOOKS.create9`/`create9ex` become armed so `ensure_hooks()` does not race in.
    redirecting: AtomicUsize,
    early_done: AtomicBool,
    told_on12_missing: AtomicBool,
    told_on12_active: AtomicBool,
    told_on12_failed: AtomicBool,
}

impl D3d9CaptureState {
    const fn new() -> Self {
        Self {
            slot: peerparty_base::sync::traced::Mutex::new(
                "video.d3d9.capture",
                CaptureSlot::new(),
            ),
            slot_cv: peerparty_base::sync::Condvar::new(),
            system_d3d9: AtomicUsize::new(0),
            dxvk_path: OnceLock::new(),
            dxvk: OnceLock::new(),
            redirecting: AtomicUsize::new(0),
            early_done: AtomicBool::new(false),
            told_on12_missing: AtomicBool::new(false),
            told_on12_active: AtomicBool::new(false),
            told_on12_failed: AtomicBool::new(false),
        }
    }
}

static HOOKS: D3d9CaptureHooks = D3d9CaptureHooks::new();
static STATE: D3d9CaptureState = D3d9CaptureState::new();

#[cfg(test)]
fn capture(device: usize) {
    // SAFETY: Test callers pass a live `IDirect3DDevice9*`.
    let Some(dev_ref) = (unsafe { ComRef::<IDirect3DDevice9>::from_raw(device) }) else {
        return;
    };
    let Some(back) = back_buffer(&dev_ref, None) else {
        return;
    };
    // IDirect3DSurface9::GetDesc is slot 12.
    let Some(d) = back.get_desc() else { return };
    capture_swap(&dev_ref, &back, d);
}

/// At present, after the overlay: copies `back` (with its surface descriptor `d`) for the session.
pub(super) fn capture_swap(
    dev_ref: &ComPtr<IDirect3DDevice9>,
    back: &ComPtr<IDirect3DSurface9>,
    d: SurfaceDesc,
) {
    let device = dev_ref.as_raw();
    let key = CaptureKey {
        device,
        size: (d.width, d.height),
        pixels: super::super::capture::pixels(),
        epoch: super::super::capture::epoch(),
    };
    let mut fast_taken = None;
    let mut fast_removed = None;
    let (stale, need_new) = {
        let mut slot = crate::sys::lock(&STATE.slot);
        if slot.in_use_by.is_some() {
            return;
        }
        let stale = slot.invalidate_if_stale(key, key_matches_capture);
        let need_new = slot.active.is_none() && d.width > 0 && d.height > 0;
        if need_new && slot.is_failed(key) {
            drop(slot);
            drop(stale);
            return;
        }
        if !need_new && stale.is_none() {
            if slot
                .active
                .as_ref()
                .is_some_and(D3d9Capture::is_device_removed)
            {
                fast_removed = slot.clear_active_gen();
            } else {
                let me = std::thread::current().id();
                fast_taken = slot.active.take().map(|c| {
                    slot.in_use_by = Some(me);
                    (c, slot.seq)
                });
            }
        }
        (stale, need_new)
    };
    let (taken, removed, drop_after, log_fail) = if !need_new && stale.is_none() {
        (fast_taken, fast_removed, (None, None), false)
    } else {
        let prev_gen = stale.as_ref().and_then(D3d9Capture::generation);
        drop(stale);
        let created = need_new
            .then(|| D3d9Capture::new(dev_ref, d.width, d.height, prev_gen))
            .flatten();
        let mut slot = crate::sys::lock(&STATE.slot);
        if slot.in_use_by.is_some() {
            (None, None, (None, created), false)
        } else {
            let stale2 = slot.invalidate_if_stale(key, key_matches_capture);
            let mut raced = None;
            let mut log_fail = false;
            if need_new {
                if let Some(c) = created {
                    if slot.active.is_none() && !slot.is_failed(key) {
                        slot.active = Some(c);
                    } else {
                        raced = Some(c);
                    }
                } else if slot.active.is_none() && !slot.is_failed(key) {
                    slot.mark_failed(key);
                    log_fail = true;
                }
            }
            if slot
                .active
                .as_ref()
                .is_some_and(D3d9Capture::is_device_removed)
            {
                (None, slot.clear_active_gen(), (stale2, raced), log_fail)
            } else {
                let me = std::thread::current().id();
                let t = slot.active.take().map(|c| {
                    slot.in_use_by = Some(me);
                    (c, slot.seq)
                });
                (t, None, (stale2, raced), log_fail)
            }
        }
    };
    drop(drop_after);
    if log_fail {
        log!(
            "video: no capture for this Direct3D 9 device at {}x{}; not tried again until it or its size changes",
            d.width,
            d.height
        );
    }
    if let Some(removed) = removed {
        log!("video: Direct3D 9 capture's sharing device was removed; recreating");
        let stale_gen = removed.generation();
        drop(removed);
        if let Some(g) = stale_gen {
            super::super::capture::clear_surface_for(&[g]);
        }
        return;
    }
    if let Some((c, seq)) = taken {
        struct InUseGuard {
            seq: u64,
            armed: bool,
        }
        impl InUseGuard {
            fn finish(mut self, c: D3d9Capture) {
                self.armed = false;
                let mut slot = crate::sys::lock(&STATE.slot);
                if slot.seq == self.seq && slot.active.is_none() {
                    slot.active = Some(c);
                    slot.in_use_by = None;
                    drop(slot);
                } else {
                    drop(slot);
                    drop(c); // Drop resources before waking Reset waiters.
                    crate::sys::lock(&STATE.slot).in_use_by = None;
                }
                STATE.slot_cv.notify_all();
            }
        }
        impl Drop for InUseGuard {
            fn drop(&mut self) {
                if self.armed {
                    crate::sys::lock(&STATE.slot).in_use_by = None;
                    STATE.slot_cv.notify_all();
                }
            }
        }
        // Declare guard before c so unwinding drops c before clearing in_use_by.
        let guard = InUseGuard { seq, armed: true };
        let mut c = c;
        if matches!(c.way, Way::On12 { .. }) {
            c.capture_on12(back);
        } else {
            c.collect();
            c.start(back);
        }
        guard.finish(c);
    }
}

/// Before Reset: default-pool surfaces for `dev` (or any device when `dev == 0`) must go.
/// Waits (bounded) for an in-flight `capture_swap` on another thread to drop its capture first.
pub(super) fn release_device(dev: usize) {
    let me = std::thread::current().id();
    let mut slot = crate::sys::lock(&STATE.slot);
    let removed = if dev == 0 {
        slot.clear_active_gen()
    } else {
        slot.clear_active_gen_if(|c| c.device.as_raw() == dev)
    };
    if (removed.is_some() || slot.active.is_none())
        && slot.in_use_by.is_some_and(|owner| owner != me)
    {
        let (g, _) =
            slot.wait_timeout_while(&STATE.slot_cv, std::time::Duration::from_secs(1), |s| {
                s.in_use_by.is_some_and(|owner| owner != me)
            });
        slot = g;
    }
    drop(slot);
    drop(removed);
}

pub(super) fn release_all() {
    release_device(0);
}

/// The device's frames go through Vulkan underneath (DXVK) and are copied there: this
/// side's copy goes, or the session would get two sets.
pub(super) fn lower_layer_took_over() {
    let removed = crate::sys::lock(&STATE.slot).clear_active_gen();
    if removed.is_some() {
        drop(removed);
        log!(
            "video: this Direct3D 9 device's frames go through Vulkan underneath (DXVK): copied there; this side's copy let go"
        );
    }
}

// --- DXVK & Direct3D 9On12 --------------------------------------------------------------

type Create9 = unsafe extern "system" fn(u32) -> usize;
type Create9Ex = unsafe extern "system" fn(u32, *mut usize) -> i32;

#[path = "d3d9capture_dxvk.rs"]
mod d3d9capture_dxvk;
#[path = "d3d9capture_redirect.rs"]
mod d3d9capture_redirect;
use d3d9capture_dxvk::{dxvk_dll, load_dxvk};
pub(in crate::video) use d3d9capture_redirect::module_unloaded;
#[cfg(test)]
use d3d9capture_redirect::{Create9On12, D3d9On12Args};
use d3d9capture_redirect::{RedirectingGuard, create9_on12};

pub fn redirect(system: windows_sys::Win32::Foundation::HMODULE) -> bool {
    if !crate::window::compositor_capture() || STATE.early_done.load(Ordering::Acquire) {
        return false;
    }
    let _redirecting = RedirectingGuard::enter();
    if HOOKS.create9.is_armed() || HOOKS.create9ex.is_armed() {
        let new_base = system as usize;
        let prev_base = STATE.system_d3d9.load(Ordering::Acquire);
        if prev_base != new_base {
            if prev_base == 0 {
                log!(
                    "video: d3d9.dll reloaded at {new_base:#x} after unload; early entry-point slots are write-once and cannot be re-armed"
                );
            } else {
                log!(
                    "video: d3d9.dll mapped at a different base ({prev_base:#x} -> {new_base:#x}); early entry-point slots are write-once and cannot be re-armed"
                );
            }
            return false;
        }
        return true;
    }
    STATE.system_d3d9.store(system as usize, Ordering::Release);
    if !crate::sys::wine::is_wine()
        && let Ok(setting) = std::env::var(peerparty_protocol::env::DXVK)
    {
        let local = crate::util::local_store::peerparty_dir();
        match dxvk_dll(&setting, local.as_deref())
            .into_iter()
            .find(|p| p.is_file())
        {
            Some(path) => {
                log!(
                    "video: Direct3D 9 is to be drawn through DXVK ({}): it loads at the game's first Direct3DCreate9",
                    path.display()
                );
                let _ = STATE.dxvk_path.set((path, system as usize));
            }
            None => log!(
                "video: PEERPARTY_DXVK is set, but no DXVK d3d9.dll for this game's architecture is there; Direct3D 9 is drawn as it is"
            ),
        }
    }
    let a9 = com::proc(system, c"Direct3DCreate9");
    let a9ex = com::proc(system, c"Direct3DCreate9Ex");
    crate::sys::detour::batch(|| {
        if let Some(a) = a9 {
            // SAFETY: `a` is the `Direct3DCreate9` export matching `Create9`.
            unsafe {
                HOOKS.create9.try_arm_at_batched(
                    a,
                    create9 as Create9,
                    "video",
                    "Direct3DCreate9",
                    true,
                );
            }
        }
        if let Some(a) = a9ex {
            // SAFETY: `a` is the `Direct3DCreate9Ex` export matching `Create9Ex`.
            unsafe {
                HOOKS.create9ex.try_arm_at_batched(
                    a,
                    create9ex as Create9Ex,
                    "video",
                    "Direct3DCreate9Ex",
                    true,
                );
            }
        }
    });
    let n = usize::from(HOOKS.create9.get().is_some_and(|h| h.is_enabled()))
        + usize::from(HOOKS.create9ex.get().is_some_and(|h| h.is_enabled()));
    log!(
        "video: d3d9.dll loaded in a split-screen copy: {n} of 2 entry points hooked; the Direct3D 9 hooks go in at the game's first Direct3DCreate9"
    );
    n > 0
}

thread_local! {
    /// Inside `early_hooks` or `d3d9::install`: our own Direct3DCreate9(Ex) for the
    /// throwaway device passes straight through.
    static EARLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn enter_early() -> super::super::FlagGuard {
    super::super::FlagGuard::enter(&EARLY)
}

pub(super) fn mark_early_done() {
    STATE.early_done.store(true, Ordering::Release);
}

fn early_redirect_active(
    redirecting: usize,
    any_enabled: bool,
    system_d3d9: usize,
    early_done: bool,
) -> bool {
    (redirecting > 0 || (any_enabled && system_d3d9 != 0)) && !early_done
}

/// Whether early Direct3D 9 entry-point detours are enabled on the currently loaded
/// `d3d9.dll` (or currently being armed) and still waiting to install the full Direct3D 9
/// hooks synchronously on the game's first `Direct3DCreate9(Ex)` call.
pub(in crate::video) fn has_early_redirect() -> bool {
    let any_enabled = HOOKS.create9.get().is_some_and(|h| h.is_enabled())
        || HOOKS.create9ex.get().is_some_and(|h| h.is_enabled());
    early_redirect_active(
        STATE.redirecting.load(Ordering::Acquire),
        any_enabled,
        STATE.system_d3d9.load(Ordering::Acquire),
        STATE.early_done.load(Ordering::Acquire),
    )
}

/// The game made its first Direct3D 9 object: the present, reset and device-creation
/// hooks go in now, on its thread (outside the loader lock), so the device it makes next
/// is made windowed in its pane and its frames are seen from the first.
fn early_hooks() {
    if STATE.early_done.load(Ordering::Acquire) || EARLY.with(|e| e.get()) {
        return;
    }
    let _guard = enter_early();
    if super::super::ensure_d3d9_hooks() {
        STATE.early_done.store(true, Ordering::Release);
    }
}

/// DXVK's two entry points, loaded the first time the game makes a Direct3D 9 object
/// (outside the loader lock). None when it didn't load: the game's own d3d9.dll is used.
fn dxvk() -> Option<(usize, usize)> {
    *STATE.dxvk.get_or_init(|| {
        let (path, system) = STATE.dxvk_path.get()?;
        load_dxvk(path, *system)
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create9(version: u32) -> usize {
        if EARLY.with(|e| e.get()) {
            return HOOKS.create9.call_or_default(|h| {
                // SAFETY: Forwards `Direct3DCreate9` arguments verbatim to the original trampoline.
                unsafe { h.call(version) }
            });
        }
        match dxvk() {
            Some((c9, _)) => {
                // SAFETY: `dxvk()` resolved `Direct3DCreate9` from DXVK's `d3d9.dll`.
                let f: Create9 = unsafe { std::mem::transmute(c9) };
                // SAFETY: Forwards `Direct3DCreate9` arguments verbatim to DXVK.
                unsafe { f(version) }
            }
            None => {
                early_hooks();
                let on12 = create9_on12(version);
                if on12 != 0 {
                    return on12;
                }
                HOOKS.create9.call_or_default(|h| {
                    // SAFETY: Forwards `Direct3DCreate9` arguments verbatim to the original trampoline.
                    unsafe { h.call(version) }
                })
            }
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create9ex(version: u32, out: *mut usize) -> i32 {
        if EARLY.with(|e| e.get()) {
            return HOOKS.create9ex.call_or(E_FAIL, |h| {
                // SAFETY: Forwards `Direct3DCreate9Ex` arguments verbatim to the original trampoline.
                unsafe { h.call(version, out) }
            });
        }
        match dxvk() {
            Some((_, c9ex)) => {
                // SAFETY: `dxvk()` resolved `Direct3DCreate9Ex` from DXVK's `d3d9.dll`.
                let f: Create9Ex = unsafe { std::mem::transmute(c9ex) };
                // SAFETY: Forwards `Direct3DCreate9Ex` arguments verbatim to DXVK.
                unsafe { f(version, out) }
            }
            None => {
                early_hooks();
                HOOKS.create9ex.call_or(E_FAIL, |h| {
                    // SAFETY: Forwards `Direct3DCreate9Ex` arguments verbatim to the original trampoline.
                    unsafe { h.call(version, out) }
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "d3d9capture_tests.rs"]
mod tests;
