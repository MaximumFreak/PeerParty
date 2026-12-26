//! Direct3D 12 games: the overlay is drawn with d3d11.rs through D3D11On12, on the
//! game's own direct command queue, so it lands in the back buffer before the present
//! that follows. That queue is learnt from `ID3D12CommandQueue::ExecuteCommandLists`
//! (slot 10; its address comes from a throwaway device and queue), the first time the
//! game submits on a direct queue after the hook goes in.
//!
//! Each back buffer is wrapped once (`CreateWrappedResource`, PRESENT state in and out)
//! and acquired / released around the draw; `release_buffers` lets them go before the
//! game resizes its swap chain.

#[path = "d3d12_com.rs"]
pub(super) mod d3d12_com;

use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
};
use peerparty_base::com::{ComIid, ComPtr, ComRef, Guid, IUnknown};
use peerparty_base::sync::traced::Mutex;
use std::collections::BTreeMap;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::com;
use super::{Frame, d3d11};
use crate::log;
use crate::sys::detour::DetourSlot;
use d3d12_com::{
    D3d11On12DeviceExt, D3d12CommandQueueExt, D3d12DeviceExt, DxgiSwapChain3Ext, ID3D11On12Device,
    ID3D12CommandQueue, ID3D12Device, ID3D12Resource, IDXGISwapChain3,
};

type Execute = unsafe extern "system" fn(usize, u32, *const usize);

/// How many direct queues are kept (a game has one or two; a few more over its life as
/// it remakes its device).
const MAX_QUEUES: usize = 8;
/// Lock-free cache of non-direct (COMPUTE/COPY) command queues so modern D3D12 engines
/// don't pay `catch_unwind` + `GetDesc` COM vcalls on every compute/copy submission.
const MAX_IGNORED: usize = 16;
/// Maximum tracked `(swap_chain -> queue)` entries before evicting the oldest.
const MAX_SWAP_QUEUES: usize = 16;

/// Armed D3D12 command-queue detour (`DetourSlot`, write-once during install, lock-free on read).
struct D3d12Hooks {
    execute: DetourSlot<Execute>,
    install_once: Once,
}

impl D3d12Hooks {
    const fn new() -> Self {
        Self {
            execute: DetourSlot::new(),
            install_once: Once::new(),
        }
    }
}

#[derive(Clone, Copy)]
struct DirectQueueEntry {
    device: usize,
    order: u64,
    in_present: bool,
}

/// Bounded map of direct command queues (`queue -> DirectQueueEntry`), avoiding
/// hot-path linear scans, preferring queues observed during `dxgi::in_present()`, and
/// tracking FIFO eviction order cleanly.
struct DirectQueueTable {
    entries: BTreeMap<usize, DirectQueueEntry>,
    clock: u64,
}

impl DirectQueueTable {
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
        }
    }

    fn contains(&self, queue: usize) -> bool {
        self.entries.contains_key(&queue)
    }

    fn mark_in_present(&mut self, queue: usize) -> bool {
        if let Some(entry) = self.entries.get_mut(&queue) {
            entry.in_present = true;
            true
        } else {
            false
        }
    }

    fn insert(&mut self, queue: usize, device: usize, in_present: bool) -> Option<usize> {
        if let Some(entry) = self.entries.get_mut(&queue) {
            if in_present {
                entry.in_present = true;
            }
            return None;
        }
        let evicted = if self.entries.len() >= MAX_QUEUES {
            // Prefer evicting the oldest non-presenting queue before any queue seen in Present.
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| (e.in_present, e.order))
                .map(|(q, _)| *q);
            if let Some(q) = oldest {
                self.entries.remove(&q);
            }
            oldest
        } else {
            None
        };
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            queue,
            DirectQueueEntry {
                device,
                order: self.clock,
                in_present,
            },
        );
        evicted
    }

    fn first_for_device(&self, device: usize) -> Option<usize> {
        self.entries
            .iter()
            .filter(|(_, e)| e.device == device)
            .min_by_key(|(_, e)| (!e.in_present, e.order))
            .map(|(queue, _)| *queue)
    }

    fn has_device(&self, device: usize) -> bool {
        self.entries.values().any(|e| e.device == device)
    }

    fn remove_device(&mut self, device: usize) -> Vec<usize> {
        let removed: Vec<usize> = self
            .entries
            .iter()
            .filter(|(_, e)| e.device == device)
            .map(|(queue, _)| *queue)
            .collect();
        for queue in &removed {
            self.entries.remove(queue);
        }
        removed
    }

    fn sync_direct(&self, slots: &[AtomicUsize; MAX_QUEUES]) {
        let mut iter = self.entries.keys().copied();
        for slot in slots {
            slot.store(iter.next().unwrap_or(0), Ordering::Relaxed);
        }
    }

    fn sync_present_direct(&self, slots: &[AtomicUsize; MAX_QUEUES]) {
        let mut iter = self
            .entries
            .iter()
            .filter(|(_, e)| e.in_present)
            .map(|(q, _)| *q);
        for slot in slots {
            slot.store(iter.next().unwrap_or(0), Ordering::Relaxed);
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Bounded map of swap chains to their presenting command queue (`swap -> (queue, order)`).
struct SwapQueueTable {
    entries: BTreeMap<usize, (usize, u64)>,
    clock: u64,
}

impl SwapQueueTable {
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
        }
    }

    /// Inserts or updates `swap -> queue`. Returns `(old_queue_to_release, changed_existing)`.
    fn upsert(&mut self, swap: usize, queue: usize) -> (Option<usize>, bool) {
        self.clock = self.clock.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(&swap) {
            let changed = entry.0 != queue;
            let old = std::mem::replace(&mut entry.0, queue);
            entry.1 = self.clock;
            return (Some(old), changed);
        }
        let evicted = if self.entries.len() >= MAX_SWAP_QUEUES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (_, order))| *order)
                .map(|(s, _)| *s);
            oldest.and_then(|s| self.entries.remove(&s).map(|(q, _)| q))
        } else {
            None
        };
        self.entries.insert(swap, (queue, self.clock));
        (evicted, false)
    }

    fn get(&self, swap: usize) -> Option<usize> {
        self.entries.get(&swap).map(|(q, _)| *q)
    }

    fn remove(&mut self, swap: usize) -> Option<usize> {
        self.entries.remove(&swap).map(|(q, _)| q)
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Consolidated Direct3D 12 command-queue discovery and swap-chain queue tracking state.
///
/// Lock discipline:
/// - `queues` (`video.d3d12.queues`) and `swap_queues` (`video.d3d12.swap_queues`) are
///   independent leaf `traced::Mutex`es; neither is ever acquired while holding the other,
///   and COM `Release` calls always happen after dropping the lock.
/// - `direct`, `ignored`, and `ignored_next` are lock-free atomics (`Relaxed`) read on
///   every `ExecuteCommandLists` submission before touching `queues`.
/// - `has_queues` and `has_swaps` (`Acquire`/`Release`) short-circuit empty lookups
///   without taking their mutexes.
struct D3d12State {
    /// Direct command queues the game submitted on, with their device (AddRef'd, kept).
    queues: Mutex<DirectQueueTable>,
    has_queues: AtomicBool,
    /// Lock-free mirror of `queues`'s keys so `ExecuteCommandLists` skips locking on hits.
    direct: [AtomicUsize; MAX_QUEUES],
    /// Lock-free mirror of `queues`'s keys already observed during `dxgi::in_present()`.
    present_direct: [AtomicUsize; MAX_QUEUES],
    ignored: [AtomicUsize; MAX_IGNORED],
    ignored_next: AtomicUsize,
    /// Swap chains and the queue each was made on (AddRef'd, kept).
    swap_queues: Mutex<SwapQueueTable>,
    has_swaps: AtomicBool,
}

impl D3d12State {
    const fn new() -> Self {
        Self {
            queues: Mutex::new("video.d3d12.queues", DirectQueueTable::new()),
            has_queues: AtomicBool::new(false),
            direct: [const { AtomicUsize::new(0) }; MAX_QUEUES],
            present_direct: [const { AtomicUsize::new(0) }; MAX_QUEUES],
            ignored: [const { AtomicUsize::new(0) }; MAX_IGNORED],
            ignored_next: AtomicUsize::new(0),
            swap_queues: Mutex::new("video.d3d12.swap_queues", SwapQueueTable::new()),
            has_swaps: AtomicBool::new(false),
        }
    }

    fn is_direct(&self, queue: usize) -> bool {
        self.direct
            .iter()
            .any(|d| d.load(Ordering::Relaxed) == queue)
    }

    fn is_present_direct(&self, queue: usize) -> bool {
        self.present_direct
            .iter()
            .any(|d| d.load(Ordering::Relaxed) == queue)
    }

    fn is_ignored(&self, queue: usize) -> bool {
        self.ignored
            .iter()
            .any(|d| d.load(Ordering::Relaxed) == queue)
    }

    fn mark_ignored(&self, queue: usize) {
        let idx = self.ignored_next.fetch_add(1, Ordering::Relaxed) % MAX_IGNORED;
        self.ignored[idx].store(queue, Ordering::Relaxed);
    }

    fn clear_ignored(&self) {
        for slot in &self.ignored {
            slot.store(0, Ordering::Relaxed);
        }
    }

    fn unignore(&self, queue: usize) {
        for slot in &self.ignored {
            let _ = slot.compare_exchange(queue, 0, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

static HOOKS: D3d12Hooks = D3d12Hooks::new();
static STATE: D3d12State = D3d12State::new();

/// Hooks ExecuteCommandLists, once d3d12.dll is loaded (again later if it wasn't yet).
pub fn install() {
    if HOOKS.execute.get().is_some() || com::module("d3d12.dll").is_null() {
        return;
    }
    HOOKS.install_once.call_once(install_now);
}

fn install_now() {
    type Create = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    let Some(f) = com::proc(com::module("d3d12.dll"), c"D3D12CreateDevice") else {
        return;
    };
    // SAFETY: `D3D12CreateDevice` matches the `Create` signature from d3d12.h.
    let create: Create = unsafe { std::mem::transmute(f) };
    let mut dev = 0usize;
    // SAFETY: `&ID3D12Device::IID` and `&mut dev` are valid pointers for `D3D12CreateDevice`.
    let hr = unsafe { create(0, 0xb000, &ID3D12Device::IID, &mut dev) };
    let Some(dev) = (if hr >= 0 {
        // SAFETY: `D3D12CreateDevice` succeeded and returned an owned `ID3D12Device`.
        unsafe { ComPtr::<ID3D12Device>::from_raw(dev) }
    } else {
        None
    }) else {
        log!("present: no throwaway D3D12 device; D3D12 games can't show the overlay inside");
        return;
    };
    // D3D12_COMMAND_QUEUE_DESC: type DIRECT, priority, flags, node mask.
    let desc = [0u32; 4];
    let Ok(queue) = dev.create_command_queue(&desc) else {
        return;
    };
    // SAFETY: `queue.as_raw()` is a live `ID3D12CommandQueue` pointer.
    let unwrapped_queue = unsafe { com::unwrap_reshade::<ID3D12CommandQueue>(queue.as_raw()) };
    let queue_raw = unwrapped_queue
        .as_ref()
        .map_or(queue.as_raw(), ComPtr::as_raw);
    let addr = com::hook_slot(queue_raw, 10);
    drop(unwrapped_queue);
    drop(queue);
    drop(dev);
    let _ = HOOKS.execute.try_arm_at(
        addr,
        execute_hook as Execute,
        "present",
        "ExecuteCommandLists",
        true,
    );
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn execute_hook(queue: usize, n: u32, lists: *const usize) {
        if queue != 0 && !STATE.is_ignored(queue) {
            let in_present = super::dxgi::in_present();
            let need_note = if in_present {
                !STATE.is_present_direct(queue)
            } else {
                !STATE.is_direct(queue)
            };
            if need_note {
                let _ = std::panic::catch_unwind(|| note_queue(queue, in_present));
            }
        }
        HOOKS
            .execute
            // SAFETY: `hook` is the original `ExecuteCommandLists` trampoline; forwarding args verbatim.
            .call_or_default(|hook| unsafe { hook.call(queue, n, lists) });
    }
}

fn note_queue(queue: usize, in_present: bool) {
    if STATE.is_ignored(queue) {
        return;
    }
    if in_present {
        if STATE.is_present_direct(queue) {
            return;
        }
        if STATE.is_direct(queue) {
            let mut q = crate::sys::lock(&STATE.queues);
            if q.mark_in_present(queue) {
                q.sync_present_direct(&STATE.present_direct);
                return;
            }
        }
    } else if STATE.is_direct(queue) {
        return;
    }
    // SAFETY: `queue` is a live `ID3D12CommandQueue` passed into `ExecuteCommandLists`.
    let Some(queue_ref) = (unsafe { ComRef::<ID3D12CommandQueue>::from_raw(queue) }) else {
        return;
    };
    let desc = queue_ref.desc();
    if desc[0] != 0 {
        STATE.mark_ignored(queue);
        return; // not a direct queue
    }
    let (old, dev) = {
        let mut q = crate::sys::lock(&STATE.queues);
        if q.contains(queue) {
            if in_present && q.mark_in_present(queue) {
                q.sync_present_direct(&STATE.present_direct);
            }
            return;
        }
        let Some(dev) = queue_ref.device() else {
            return;
        };
        let old = q.insert(
            queue_ref.to_owned_ptr().into_raw(),
            dev.as_raw(),
            in_present,
        );
        q.sync_direct(&STATE.direct);
        q.sync_present_direct(&STATE.present_direct);
        STATE.has_queues.store(!q.is_empty(), Ordering::Release);
        (old, dev)
    };
    drop(dev);
    if let Some(old) = old {
        // SAFETY: `old` was previously stored from `to_owned_ptr().into_raw()` and removed from the table.
        drop(unsafe { ComPtr::<ID3D12CommandQueue>::from_raw(old) });
    }
}

/// An `AddRef`'d `ID3D12CommandQueue` reference, released on drop.
pub struct QueueRef(ComPtr<ID3D12CommandQueue>);

impl QueueRef {
    pub fn raw(&self) -> usize {
        self.0.as_raw()
    }
}

/// A swap chain was made on `device` (fullscreen.rs's CreateSwapChain hooks): for
/// Direct3D 12 that's the queue it presents on, which it doesn't hand back later.
pub fn note_swap(swap: usize, device: usize) {
    if swap == 0 {
        return;
    }
    // SAFETY: `device` is a live COM pointer passed to `CreateSwapChain*`.
    let Some(device_ref) = (unsafe { ComRef::<IUnknown>::from_raw(device) }) else {
        return;
    };
    let Some(queue) = device_ref.query::<ID3D12CommandQueue>() else {
        return;
    };
    STATE.unignore(queue.as_raw());
    let (old, changed) = {
        let mut q = crate::sys::lock(&STATE.swap_queues);
        let res = q.upsert(swap, queue.into_raw());
        STATE.has_swaps.store(!q.is_empty(), Ordering::Release);
        res
    };
    if changed {
        log!(
            "video: the Direct3D 12 swap chain presents on another queue now; the overlay and copies follow it"
        );
    }
    if let Some(old) = old {
        // SAFETY: `old` was previously stored from `queue.into_raw()` and replaced/evicted.
        drop(unsafe { ComPtr::<ID3D12CommandQueue>::from_raw(old) });
    }
}

/// The queue Direct3D 12 swap chain `swap` was made on, if its making was seen,
/// AddRef'd while holding `swap_queues`.
pub fn swap_queue(swap: usize) -> Option<QueueRef> {
    if !STATE.has_swaps.load(Ordering::Acquire) {
        return None;
    }
    let q = crate::sys::lock(&STATE.swap_queues);
    let queue = q.get(swap)?;
    // SAFETY: `queue` is kept alive by our owned ref in `swap_queues` while the lock is held.
    unsafe { ComRef::<ID3D12CommandQueue>::from_raw(queue) }.map(|r| QueueRef(r.to_owned_ptr()))
}

/// Drops `swap`'s held command-queue reference (when its window is destroyed).
pub fn forget_swap(swap: usize) {
    let old = if STATE.has_swaps.load(Ordering::Acquire) {
        let mut q = crate::sys::lock(&STATE.swap_queues);
        let old = q.remove(swap);
        STATE.has_swaps.store(!q.is_empty(), Ordering::Release);
        old
    } else {
        None
    };
    STATE.clear_ignored();
    if let Some(queue) = old {
        // SAFETY: `queue` was owned by `swap_queues` and has now been removed.
        drop(unsafe { ComPtr::<ID3D12CommandQueue>::from_raw(queue) });
    }
}

/// Drops all held direct-queue references for `device` (when the last swap chain on it
/// goes away), so PeerParty never keeps the game's Direct3D 12 device alive past shutdown.
pub fn forget_device(device: usize) {
    if device == 0 {
        return;
    }
    let removed = if STATE.has_queues.load(Ordering::Acquire) {
        let mut q = crate::sys::lock(&STATE.queues);
        let out = q.remove_device(device);
        q.sync_direct(&STATE.direct);
        q.sync_present_direct(&STATE.present_direct);
        STATE.has_queues.store(!q.is_empty(), Ordering::Release);
        out
    } else {
        Vec::new()
    };
    STATE.clear_ignored();
    for queue in removed {
        // SAFETY: Each `queue` was owned by `queues` and has now been removed.
        drop(unsafe { ComPtr::<ID3D12CommandQueue>::from_raw(queue) });
    }
}

/// The queue an overlay for `swap` on `device` submits on (as `Renderer::new` picks it),
/// AddRef'd while holding the map lock: released when the guard drops.
fn acquire_queue(device: usize, swap: usize) -> Option<QueueRef> {
    swap_queue(swap).or_else(|| queue_of(device))
}

/// The first direct queue of `device` the game submitted on, AddRef'd while holding
/// `queues`.
pub fn queue_of(device: usize) -> Option<QueueRef> {
    if !STATE.has_queues.load(Ordering::Acquire) {
        return None;
    }
    let q = crate::sys::lock(&STATE.queues);
    let queue = q.first_for_device(device)?;
    // SAFETY: `queue` is kept alive by our owned ref in `queues` while the lock is held.
    unsafe { ComRef::<ID3D12CommandQueue>::from_raw(queue) }.map(|r| QueueRef(r.to_owned_ptr()))
}

/// Whether a direct queue of `device` has been seen yet.
pub fn queue_known(device: usize) -> bool {
    STATE.has_queues.load(Ordering::Acquire) && crate::sys::lock(&STATE.queues).has_device(device)
}

struct WrappedBuffer {
    rtv: Option<ComPtr<ID3D11RenderTargetView>>,
    tex: ComPtr<ID3D11Texture2D>,
}

pub struct Renderer {
    /// Per back buffer: the wrapped texture and its render target view.
    buffers: Vec<Option<WrappedBuffer>>,
    on12: ComPtr<ID3D11On12Device>,
    d11: d3d11::Renderer,
    /// The queue it draws on.
    pub queue: usize,
}

// SAFETY: The objects are only used from the game's render thread, under the present lock.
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
        // SAFETY: `device` and `queue` are live COM pointers validated non-zero above.
        let unwrapped_dev = unsafe { com::unwrap_reshade::<ID3D12Device>(device) };
        // SAFETY: `queue` is a live `ID3D12CommandQueue` pointer.
        let unwrapped_queue = unsafe { com::unwrap_reshade::<ID3D12CommandQueue>(queue) };
        let raw_dev = unwrapped_dev.as_ref().map_or(device, ComPtr::as_raw);
        let raw_queue = unwrapped_queue.as_ref().map_or(queue, ComPtr::as_raw);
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
        let create_ptr = com::proc(com::load("d3d11.dll"), c"D3D11On12CreateDevice")?;
        // SAFETY: `D3D11On12CreateDevice` matches the `Create` signature from d3d11on12.h.
        let create: Create = unsafe { std::mem::transmute(create_ptr) };
        let (mut d11, mut ctx) = (0usize, 0usize);
        // SAFETY: `raw_dev`, `&raw_queue`, `&mut d11`, and `&mut ctx` are valid for `D3D11On12CreateDevice`.
        let hr = unsafe {
            create(
                raw_dev,
                0x20,
                std::ptr::null(),
                0,
                &raw_queue,
                1,
                0,
                &mut d11,
                &mut ctx,
                std::ptr::null_mut(),
            )
        };
        drop(unwrapped_queue);
        drop(unwrapped_dev);
        // SAFETY: `ctx` is an owned `ID3D11DeviceContext` returned by `D3D11On12CreateDevice` (or 0).
        let _ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx) };
        if hr < 0 {
            // SAFETY: `d11` is an owned `ID3D11Device` (or 0) if partially populated before failure.
            drop(unsafe { ComPtr::<ID3D11Device>::from_raw(d11) });
            log!("present: D3D11On12CreateDevice failed ({hr:#x})");
            return None;
        }
        // SAFETY: `D3D11On12CreateDevice` succeeded and returned an owned `ID3D11Device`.
        let Some(d11_dev) = (unsafe { ComPtr::<ID3D11Device>::from_raw(d11) }) else {
            log!("present: D3D11On12CreateDevice failed ({hr:#x})");
            return None;
        };
        drop(_ctx);
        let on12 = d11_dev.query::<ID3D11On12Device>();
        let r = d3d11::Renderer::new(d11_dev.as_raw());
        drop(d11_dev);
        match (r, on12) {
            (Some(d11), Some(on12)) => Some(Renderer {
                buffers: Vec::new(),
                on12,
                d11,
                queue,
            }),
            _ => {
                log!(
                    "present: no Direct3D 11 drawing on the Direct3D 12 game's queue; the overlay isn't drawn inside its frames"
                );
                None
            }
        }
    }

    fn wrap_resource(&mut self, i: usize, res: &ComPtr<ID3D12Resource>) -> Option<usize> {
        if self.buffers.get(i).and_then(|b| b.as_ref()).is_some() {
            return Some(i);
        }
        // D3D11_RESOURCE_FLAGS: bind as a render target.
        let flags = [0x20u32, 0, 0, 0];
        let tex = self.on12.create_wrapped_resource(res, &flags, 0, 0)?;
        let rtv = self.d11.rtv_for_tex(&tex);
        if self.buffers.len() <= i {
            self.buffers.resize_with(i + 1, || None);
        }
        self.buffers[i] = Some(WrappedBuffer { rtv, tex });
        Some(i)
    }

    fn buffer(&mut self, swap3: &ComPtr<IDXGISwapChain3>, i: usize) -> Option<usize> {
        if self.buffers.get(i).and_then(|b| b.as_ref()).is_some() {
            return Some(i);
        }
        let res = swap3.buffer::<ID3D12Resource>(i as u32)?;
        self.wrap_resource(i, &res)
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
        // SAFETY: `resource` is a live `ID3D12Resource` back-buffer pointer owned by the swap chain.
        let Some(res_ref) = (unsafe { ComRef::<ID3D12Resource>::from_raw(resource) }) else {
            return false;
        };
        let Some(idx) = self.wrap_resource(index, &res_ref) else {
            return false;
        };
        let Some(buf) = self.buffers[idx].as_ref() else {
            return false;
        };
        let Some(rtv) = buf.rtv.as_ref() else {
            return false;
        };
        self.on12.acquire_wrapped_resources(&buf.tex);
        self.d11.hdr10 = hdr10;
        self.d11.draw_rtv(rtv, w, h, f);
        self.on12.release_wrapped_resources(&buf.tex);
        self.d11.flush();
        true
    }

    /// Draws `f` into the buffer `swap` presents next (`hdr10`: in HDR10's colour space).
    pub fn draw(&mut self, swap: usize, w: u32, h: u32, f: &Frame, hdr10: bool) -> bool {
        // SAFETY: `swap` is a live DXGI swap-chain COM pointer.
        let Some(swap_ref) = (unsafe { ComRef::<IUnknown>::from_raw(swap) }) else {
            return false;
        };
        let Some(swap3) = swap_ref.query::<IDXGISwapChain3>() else {
            return false;
        };
        let i = swap3.current_back_buffer_index() as usize;
        let Some(idx) = self.buffer(&swap3, i) else {
            return false;
        };
        drop(swap3);
        let Some(buf) = self.buffers[idx].as_ref() else {
            return false;
        };
        let Some(rtv) = buf.rtv.as_ref() else {
            return false;
        };
        self.on12.acquire_wrapped_resources(&buf.tex);
        self.d11.hdr10 = hdr10;
        self.d11.draw_rtv(rtv, w, h, f);
        self.on12.release_wrapped_resources(&buf.tex);
        self.d11.flush();
        true
    }

    pub fn release_buffers(&mut self) {
        self.buffers.clear();
        self.d11.flush();
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.release_buffers();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_queue_table_inserts_evicts_oldest_and_forgets_device() {
        let mut table = DirectQueueTable::new();
        for i in 1..=MAX_QUEUES {
            let dev = if i <= 2 { 0xD1 } else { 0xD2 };
            assert_eq!(table.insert(0x100 + i, dev, false), None);
        }
        // Duplicate insert is a no-op.
        assert_eq!(table.insert(0x101, 0xD1, false), None);
        assert_eq!(table.first_for_device(0xD1), Some(0x101));
        assert!(table.has_device(0xD1));

        // Exceeding MAX_QUEUES evicts the oldest queue (0x101).
        assert_eq!(table.insert(0x200, 0xD3, false), Some(0x101));
        assert!(!table.contains(0x101));
        assert_eq!(table.first_for_device(0xD1), Some(0x102));

        // Removing device 0xD1 drops its remaining queue and updates direct slots.
        let removed = table.remove_device(0xD1);
        assert_eq!(removed, vec![0x102]);
        assert!(!table.has_device(0xD1));

        let slots = [const { AtomicUsize::new(0) }; MAX_QUEUES];
        table.sync_direct(&slots);
        assert!(slots.iter().any(|s| s.load(Ordering::Relaxed) == 0x200));
        assert!(!slots.iter().any(|s| s.load(Ordering::Relaxed) == 0x102));
    }

    #[test]
    fn direct_queue_table_prefers_present_queue_over_earlier_queue() {
        let mut table = DirectQueueTable::new();
        assert_eq!(table.insert(0x101, 0xD1, false), None);
        assert_eq!(table.insert(0x102, 0xD1, false), None);
        assert_eq!(table.first_for_device(0xD1), Some(0x101));

        // Promoting 0x102 when observed during IN_PRESENT makes it preferred over 0x101.
        assert!(table.mark_in_present(0x102));
        assert_eq!(table.first_for_device(0xD1), Some(0x102));

        let present_slots = [const { AtomicUsize::new(0) }; MAX_QUEUES];
        table.sync_present_direct(&present_slots);
        assert!(
            present_slots
                .iter()
                .any(|s| s.load(Ordering::Relaxed) == 0x102)
        );
        assert!(
            !present_slots
                .iter()
                .any(|s| s.load(Ordering::Relaxed) == 0x101)
        );

        // Fill table to capacity and confirm non-present 0x101 is evicted before presenting 0x102.
        for i in 3..=MAX_QUEUES {
            assert_eq!(table.insert(0x100 + i, 0xD2, false), None);
        }
        assert_eq!(table.insert(0x200, 0xD3, false), Some(0x101));
        assert!(table.contains(0x102));
        assert_eq!(table.first_for_device(0xD1), Some(0x102));
    }

    #[test]
    fn swap_queue_table_updates_replaces_evicts_and_forgets() {
        let mut table = SwapQueueTable::new();
        for i in 1..=MAX_SWAP_QUEUES {
            assert_eq!(table.upsert(0x1000 + i, 0x2000 + i), (None, false));
        }
        assert_eq!(table.get(0x1001), Some(0x2001));

        // Updating an existing swap chain replaces its queue and reports the change.
        assert_eq!(table.upsert(0x1001, 0x3001), (Some(0x2001), true));
        assert_eq!(table.get(0x1001), Some(0x3001));
        // Updating to the same queue returns the old ref without flagging a change.
        assert_eq!(table.upsert(0x1001, 0x3001), (Some(0x3001), false));

        // Adding a new swap chain beyond capacity evicts the oldest untouched entry (0x1002).
        assert_eq!(table.upsert(0x9999, 0xAAAA), (Some(0x2002), false));
        assert_eq!(table.get(0x1002), None);
        assert_eq!(table.get(0x9999), Some(0xAAAA));

        assert_eq!(table.remove(0x9999), Some(0xAAAA));
        assert_eq!(table.get(0x9999), None);
    }

    #[test]
    fn ignored_queue_cache_tracks_unignores_and_clears() {
        let state = D3d12State::new();
        assert!(!state.is_ignored(0x500));
        state.mark_ignored(0x500);
        state.mark_ignored(0x600);
        assert!(state.is_ignored(0x500));
        assert!(state.is_ignored(0x600));
        state.unignore(0x500);
        assert!(!state.is_ignored(0x500));
        assert!(state.is_ignored(0x600));
        state.clear_ignored();
        assert!(!state.is_ignored(0x600));
    }
}
