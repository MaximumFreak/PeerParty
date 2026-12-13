//! Direct3D 12 games: the overlay is drawn with d3d11.rs through D3D11On12, on the
//! game's own direct command queue, so it lands in the back buffer before the present
//! that follows. That queue is learnt from `ID3D12CommandQueue::ExecuteCommandLists`
//! (slot 10; its address comes from a throwaway device and queue), the first time the
//! game submits on a direct queue after the hook goes in.
//!
//! Each back buffer is wrapped once (`CreateWrappedResource`, PRESENT state in and out)
//! and acquired / released around the draw; `release_buffers` lets them go before the
//! game resizes its swap chain.

use peerparty_core::sync::traced::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use retour::GenericDetour;

use super::com::{
    self, Guid, IID_ID3D11ON12DEVICE, IID_ID3D11TEXTURE2D, IID_ID3D12COMMANDQUEUE,
    IID_ID3D12DEVICE, IID_ID3D12RESOURCE, release, vcall,
};
use super::{Frame, d3d11};
use crate::log;
use crate::sys::hook::with_lock;

type Execute = unsafe extern "system" fn(usize, u32, *const usize);
static EXECUTE: OnceLock<GenericDetour<Execute>> = OnceLock::new();

/// Direct command queues the game submitted on, with their device (AddRef'd, kept).
static QUEUES: Mutex<Vec<(usize, usize)>> = Mutex::new("video.d3d12.queues", Vec::new());

/// Hooks ExecuteCommandLists, once d3d12.dll is loaded (again later if it wasn't yet).
pub fn install() {
    if EXECUTE.get().is_some() || com::module("d3d12.dll").is_null() {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(install_now);
}

fn install_now() {
    type Create = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    let Some(f) = com::proc(com::module("d3d12.dll"), c"D3D12CreateDevice") else {
        return;
    };
    let create: Create = unsafe { std::mem::transmute(f) };
    let mut dev = 0usize;
    if unsafe { create(0, 0xb000, &IID_ID3D12DEVICE, &mut dev) } < 0 || dev == 0 {
        log!("present: no throwaway D3D12 device; D3D12 games can't show the overlay inside");
        return;
    }
    // D3D12_COMMAND_QUEUE_DESC: type DIRECT, priority, flags, node mask.
    let desc = [0u32; 4];
    let mut queue = 0usize;
    // ID3D12Device::CreateCommandQueue is slot 8.
    if vcall!(
        dev,
        8,
        fn(*const u32, *const Guid, *mut usize) -> i32,
        desc.as_ptr(),
        &IID_ID3D12COMMANDQUEUE,
        &mut queue
    ) < 0
    {
        release(dev);
        return;
    }
    let addr = com::slot(queue, 10);
    release(queue);
    release(dev);
    with_lock(|| {
        let target: Execute = unsafe { std::mem::transmute(addr) };
        match unsafe { GenericDetour::new(target, execute_hook as Execute) } {
            Ok(h) => {
                let _ = EXECUTE.set(h);
                if crate::sys::hook::frozen(addr, || unsafe { EXECUTE.get().unwrap().enable() })
                    .is_err()
                {
                    log!("present: ExecuteCommandLists not enabled");
                }
            }
            Err(e) => log!("present: ExecuteCommandLists not hooked: {e}"),
        }
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn execute_hook(queue: usize, n: u32, lists: *const usize) {
        if queue != 0
            && !DIRECT.iter().any(|d| d.load(Ordering::Relaxed) == queue)
            && !IGNORED.iter().any(|d| d.load(Ordering::Relaxed) == queue)
        {
            let _ = std::panic::catch_unwind(|| note_queue(queue));
        }
        unsafe { EXECUTE.get().unwrap().call(queue, n, lists) }
    }
}

/// How many direct queues are kept (a game has one or two; a few more over its life as
/// it remakes its device).
const MAX_QUEUES: usize = 8;
/// Lock-free cache of non-direct (COMPUTE/COPY) command queues so modern D3D12 engines
/// don't pay `catch_unwind` + `GetDesc` COM vcalls on every compute/copy submission.
const MAX_IGNORED: usize = 16;

/// QUEUES' queues, read without its lock: a game submits many times a frame, compute
/// and copy queues too. A queue in QUEUES is AddRef'd, so its address isn't reused.
static DIRECT: [AtomicUsize; MAX_QUEUES] = [const { AtomicUsize::new(0) }; MAX_QUEUES];
static IGNORED: [AtomicUsize; MAX_IGNORED] = [const { AtomicUsize::new(0) }; MAX_IGNORED];
static IGNORED_NEXT: AtomicUsize = AtomicUsize::new(0);

fn clear_ignored() {
    for slot in &IGNORED {
        slot.store(0, Ordering::Relaxed);
    }
}

fn unignore(queue: usize) {
    for slot in &IGNORED {
        let _ = slot.compare_exchange(queue, 0, Ordering::Relaxed, Ordering::Relaxed);
    }
}

fn note_queue(queue: usize) {
    if DIRECT.iter().any(|d| d.load(Ordering::Relaxed) == queue)
        || IGNORED.iter().any(|d| d.load(Ordering::Relaxed) == queue)
    {
        return;
    }
    // ID3D12CommandQueue::GetDesc (slot 18) returns its struct through a hidden pointer.
    let mut desc = [0u32; 4];
    vcall!(queue, 18, fn(*mut u32) -> *mut u32, desc.as_mut_ptr());
    if desc[0] != 0 {
        let idx = IGNORED_NEXT.fetch_add(1, Ordering::Relaxed) % MAX_IGNORED;
        IGNORED[idx].store(queue, Ordering::Relaxed);
        return; // not a direct queue
    }
    let (old, dev) = {
        let mut q = crate::sys::lock(&QUEUES);
        if q.iter().any(|(x, _)| *x == queue) {
            return;
        }
        let mut dev = 0usize;
        // ID3D12DeviceChild::GetDevice is slot 7.
        if vcall!(
            queue,
            7,
            fn(*const Guid, *mut usize) -> i32,
            &IID_ID3D12DEVICE,
            &mut dev
        ) < 0
        {
            return;
        }
        let old = (q.len() >= MAX_QUEUES).then(|| q.remove(0).0);
        vcall!(queue, 1, fn() -> u32);
        q.push((queue, dev));
        for (i, d) in DIRECT.iter().enumerate() {
            d.store(q.get(i).map_or(0, |(x, _)| *x), Ordering::Relaxed);
        }
        (old, dev)
    };
    release(dev);
    if let Some(old) = old {
        release(old);
    }
}

/// An `AddRef`'d `ID3D12CommandQueue` reference, released on drop.
pub struct QueueRef(usize);

impl QueueRef {
    pub fn raw(&self) -> usize {
        self.0
    }
}

impl Drop for QueueRef {
    fn drop(&mut self) {
        release(self.0);
    }
}

/// Swap chains and the queue each was made on (AddRef'd, kept).
static SWAP_QUEUES: Mutex<Vec<(usize, usize)>> = Mutex::new("video.d3d12.swap_queues", Vec::new());

/// A swap chain was made on `device` (fullscreen.rs's CreateSwapChain hooks): for
/// Direct3D 12 that's the queue it presents on, which it doesn't hand back later.
pub fn note_swap(swap: usize, device: usize) {
    if swap == 0 || device == 0 {
        return;
    }
    let queue = com::query(device, &IID_ID3D12COMMANDQUEUE);
    if queue == 0 {
        return;
    }
    unignore(queue);
    let old = {
        let mut q = crate::sys::lock(&SWAP_QUEUES);
        if let Some(e) = q.iter_mut().find(|(s, _)| *s == swap) {
            if e.1 != queue {
                log!(
                    "video: the Direct3D 12 swap chain presents on another queue now; the overlay and copies follow it"
                );
            }
            Some(std::mem::replace(&mut e.1, queue))
        } else {
            let old = (q.len() >= 16).then(|| q.remove(0).1);
            q.push((swap, queue));
            old
        }
    };
    if let Some(old) = old {
        release(old);
    }
}

/// The queue Direct3D 12 swap chain `swap` was made on, if its making was seen,
/// AddRef'd while holding `SWAP_QUEUES`.
pub fn swap_queue(swap: usize) -> Option<QueueRef> {
    let q = crate::sys::lock(&SWAP_QUEUES);
    let queue = q.iter().find(|(s, _)| *s == swap).map(|(_, q)| *q)?;
    vcall!(queue, 1, fn() -> u32);
    Some(QueueRef(queue))
}

/// Drops `swap`'s held command-queue reference (when its window is destroyed).
pub fn forget_swap(swap: usize) {
    let old = {
        let mut q = crate::sys::lock(&SWAP_QUEUES);
        q.iter()
            .position(|(s, _)| *s == swap)
            .map(|i| q.remove(i).1)
    };
    clear_ignored();
    if let Some(queue) = old {
        release(queue);
    }
}

/// Drops all held direct-queue references for `device` (when the last swap chain on it
/// goes away), so PeerParty never keeps the game's Direct3D 12 device alive past shutdown.
pub fn forget_device(device: usize) {
    if device == 0 {
        return;
    }
    let removed: Vec<usize> = {
        let mut q = crate::sys::lock(&QUEUES);
        let mut out = Vec::new();
        q.retain(|&(queue, dev)| {
            if dev == device {
                out.push(queue);
                false
            } else {
                true
            }
        });
        for (i, d) in DIRECT.iter().enumerate() {
            d.store(q.get(i).map_or(0, |(x, _)| *x), Ordering::Relaxed);
        }
        out
    };
    clear_ignored();
    for queue in removed {
        release(queue);
    }
}

/// The queue an overlay for `swap` on `device` submits on (as `Renderer::new` picks it),
/// AddRef'd while holding the map lock: released when the guard drops.
fn acquire_queue(device: usize, swap: usize) -> Option<QueueRef> {
    swap_queue(swap).or_else(|| queue_of(device))
}

/// The first direct queue of `device` the game submitted on, AddRef'd while holding
/// `QUEUES`.
pub fn queue_of(device: usize) -> Option<QueueRef> {
    let q = crate::sys::lock(&QUEUES);
    let queue = q.iter().find(|(_, d)| *d == device).map(|(q, _)| *q)?;
    vcall!(queue, 1, fn() -> u32);
    Some(QueueRef(queue))
}

/// Whether a direct queue of `device` has been seen yet.
pub fn queue_known(device: usize) -> bool {
    crate::sys::lock(&QUEUES).iter().any(|(_, d)| *d == device)
}

pub struct Renderer {
    d11: d3d11::Renderer,
    on12: usize,
    /// The queue it draws on.
    pub queue: usize,
    /// Per back buffer: the wrapped texture and its render target view.
    buffers: Vec<(usize, usize)>,
}

unsafe impl Send for Renderer {}

impl Renderer {
    /// For `swap` on `device`: drawn on the queue the swap chain presents on (else the
    /// first direct queue the game submitted on), so the overlay is ordered with the
    /// game's frame and its present.
    pub fn new(device: usize, swap: usize) -> Option<Renderer> {
        let queue_ref = acquire_queue(device, swap)?;
        Self::new_on_queue(device, queue_ref.raw())
    }

    /// Creates an overlay renderer directly on a known `(device, queue)` pair (used by
    /// the zero-copy virtual DXGI swapchain without re-querying swap-queue maps).
    pub fn new_on_queue(device: usize, queue: usize) -> Option<Renderer> {
        if device == 0 || queue == 0 {
            return None;
        }
        type Create = unsafe extern "system" fn(
            usize,
            u32,
            *const u32,
            u32,
            *const usize,
            u32,
            u32,
            *mut usize,
            *mut usize,
            *mut u32,
        ) -> i32;
        let Some(create_ptr) = com::proc(com::load("d3d11.dll"), c"D3D11On12CreateDevice") else {
            return None;
        };
        let create: Create = unsafe { std::mem::transmute(create_ptr) };
        let (mut d11, mut ctx) = (0usize, 0usize);
        let hr = unsafe {
            create(
                device,
                0x20,
                std::ptr::null(),
                0,
                &queue,
                1,
                0,
                &mut d11,
                &mut ctx,
                std::ptr::null_mut(),
            )
        };
        if hr < 0 || d11 == 0 {
            release(ctx);
            log!("present: D3D11On12CreateDevice failed ({hr:#x})");
            return None;
        }
        release(ctx);
        let on12 = com::query(d11, &IID_ID3D11ON12DEVICE);
        let r = d3d11::Renderer::new(d11);
        release(d11);
        match (r, on12) {
            (Some(d11), on12) if on12 != 0 => Some(Renderer {
                d11,
                on12,
                queue,
                buffers: Vec::new(),
            }),
            (_, on12) => {
                release(on12);
                log!(
                    "present: no Direct3D 11 drawing on the Direct3D 12 game's queue; the overlay isn't drawn inside its frames"
                );
                None
            }
        }
    }

    fn wrap_resource(&mut self, i: usize, res: usize) -> Option<(usize, usize)> {
        if let Some(b) = self.buffers.get(i).filter(|b| b.0 != 0) {
            return Some(*b);
        }
        // D3D11_RESOURCE_FLAGS: bind as a render target.
        let flags = [0x20u32, 0, 0, 0];
        let mut tex = 0usize;
        let hr = vcall!(
            self.on12,
            3,
            fn(usize, *const u32, u32, u32, *const Guid, *mut usize) -> i32,
            res,
            flags.as_ptr(),
            0,
            0,
            &IID_ID3D11TEXTURE2D,
            &mut tex
        );
        if hr < 0 {
            return None;
        }
        let rtv = self.d11.rtv_for(tex);
        if self.buffers.len() <= i {
            self.buffers.resize(i + 1, (0, 0));
        }
        self.buffers[i] = (tex, rtv);
        Some((tex, rtv))
    }

    fn buffer(&mut self, swap: usize, i: usize) -> Option<(usize, usize)> {
        if let Some(b) = self.buffers.get(i).filter(|b| b.0 != 0) {
            return Some(*b);
        }
        let mut res = 0usize;
        if vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            i as u32,
            &IID_ID3D12RESOURCE,
            &mut res
        ) < 0
        {
            return None;
        }
        let wrapped = self.wrap_resource(i, res);
        release(res);
        wrapped
    }

    /// Draws `f` directly into backbuffer `resource` at slot `index` (used by the virtual
    /// DXGI swapchain without re-entering its own COM methods).
    pub fn draw_resource(
        &mut self,
        index: usize,
        resource: usize,
        w: u32,
        h: u32,
        f: &Frame,
        hdr10: bool,
    ) -> bool {
        let Some((tex, rtv)) = self.wrap_resource(index, resource) else {
            return false;
        };
        if rtv == 0 {
            return false;
        }
        vcall!(self.on12, 5, fn(*const usize, u32) -> (), &tex, 1);
        self.d11.hdr10 = hdr10;
        self.d11.draw(rtv, w, h, f);
        vcall!(self.on12, 4, fn(*const usize, u32) -> (), &tex, 1);
        self.d11.flush();
        true
    }

    /// Draws `f` into the buffer `swap` presents next (`hdr10`: in HDR10's colour space).
    pub fn draw(&mut self, swap: usize, w: u32, h: u32, f: &Frame, hdr10: bool) -> bool {
        let swap3 = com::query(swap, &com::IID_IDXGISWAPCHAIN3);
        if swap3 == 0 {
            return false;
        }
        let i = vcall!(swap3, 36, fn() -> u32) as usize;
        release(swap3);
        let Some((tex, rtv)) = self.buffer(swap, i) else {
            return false;
        };
        if rtv == 0 {
            return false;
        }
        vcall!(self.on12, 5, fn(*const usize, u32) -> (), &tex, 1);
        self.d11.hdr10 = hdr10;
        self.d11.draw(rtv, w, h, f);

        vcall!(self.on12, 4, fn(*const usize, u32) -> (), &tex, 1);
        self.d11.flush();
        true
    }

    pub fn release_buffers(&mut self) {
        for (tex, rtv) in self.buffers.drain(..) {
            release(rtv);
            release(tex);
        }
        self.d11.flush();
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.release_buffers();
        release(self.on12);
    }
}
