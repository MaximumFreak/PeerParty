//! Direct3D 12 games: the overlay is drawn with d3d11.rs through D3D11On12, on the
//! game's own direct command queue, so it lands in the back buffer before the present
//! that follows. That queue is learnt from `ID3D12CommandQueue::ExecuteCommandLists`
//! (slot 10; its address comes from a throwaway device and queue), the first time the
//! game submits on a direct queue after the hook goes in.
//!
//! Each back buffer is wrapped once (`CreateWrappedResource`, PRESENT state in and out)
//! and acquired / released around the draw; `release_buffers` lets them go before the
//! game resizes its swap chain.

use peerparty_base::sync::traced::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};

use retour::GenericDetour;

use super::com::{
    self, Guid, IID_ID3D11ON12DEVICE, IID_ID3D11TEXTURE2D, IID_ID3D12COMMANDQUEUE,
    IID_ID3D12DEVICE, IID_ID3D12RESOURCE, release, vcall,
};
use super::{Frame, d3d11};
use crate::log;
use crate::sys::hook::with_lock;

type Execute = unsafe extern "system" fn(usize, u32, *const usize);

/// How many direct queues are kept (a game has one or two; a few more over its life as
/// it remakes its device).
const MAX_QUEUES: usize = 8;
/// Lock-free cache of non-direct (COMPUTE/COPY) command queues so modern D3D12 engines
/// don't pay `catch_unwind` + `GetDesc` COM vcalls on every compute/copy submission.
const MAX_IGNORED: usize = 16;
/// Maximum tracked `(swap_chain -> queue)` entries before evicting the oldest.
const MAX_SWAP_QUEUES: usize = 16;

/// Armed D3D12 command-queue detour (`OnceLock`, write-once during install, lock-free on read).
struct D3d12Hooks {
    execute: OnceLock<GenericDetour<Execute>>,
    install_once: Once,
}

impl D3d12Hooks {
    const fn new() -> Self {
        Self {
            execute: OnceLock::new(),
            install_once: Once::new(),
        }
    }
}

/// Bounded map of direct command queues (`queue -> (device, insertion_order)`), avoiding
/// hot-path linear scans and tracking FIFO eviction order cleanly.
struct DirectQueueTable {
    entries: BTreeMap<usize, (usize, u64)>,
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

    fn insert(&mut self, queue: usize, device: usize) -> Option<usize> {
        if self.entries.contains_key(&queue) {
            return None;
        }
        let evicted = if self.entries.len() >= MAX_QUEUES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (_, order))| *order)
                .map(|(q, _)| *q);
            if let Some(q) = oldest {
                self.entries.remove(&q);
            }
            oldest
        } else {
            None
        };
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(queue, (device, self.clock));
        evicted
    }

    fn first_for_device(&self, device: usize) -> Option<usize> {
        self.entries
            .iter()
            .filter(|(_, (dev, _))| *dev == device)
            .min_by_key(|(_, (_, order))| *order)
            .map(|(queue, _)| *queue)
    }

    fn has_device(&self, device: usize) -> bool {
        self.entries.values().any(|(dev, _)| *dev == device)
    }

    fn remove_device(&mut self, device: usize) -> Vec<usize> {
        let removed: Vec<usize> = self
            .entries
            .iter()
            .filter(|(_, (dev, _))| *dev == device)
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
                let _ = HOOKS.execute.set(h);
                if crate::sys::hook::frozen(addr, || unsafe {
                    HOOKS.execute.get().unwrap().enable()
                })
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
        if queue != 0 && !STATE.is_direct(queue) && !STATE.is_ignored(queue) {
            let _ = std::panic::catch_unwind(|| note_queue(queue));
        }
        unsafe { HOOKS.execute.get().unwrap().call(queue, n, lists) }
    }
}

fn note_queue(queue: usize) {
    if STATE.is_direct(queue) || STATE.is_ignored(queue) {
        return;
    }
    // ID3D12CommandQueue::GetDesc (slot 18) returns its struct through a hidden pointer.
    let mut desc = [0u32; 4];
    vcall!(queue, 18, fn(*mut u32) -> *mut u32, desc.as_mut_ptr());
    if desc[0] != 0 {
        STATE.mark_ignored(queue);
        return; // not a direct queue
    }
    let (old, dev) = {
        let mut q = crate::sys::lock(&STATE.queues);
        if q.contains(queue) {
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
        vcall!(queue, 1, fn() -> u32);
        let old = q.insert(queue, dev);
        q.sync_direct(&STATE.direct);
        STATE.has_queues.store(!q.is_empty(), Ordering::Release);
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
    STATE.unignore(queue);
    let (old, changed) = {
        let mut q = crate::sys::lock(&STATE.swap_queues);
        let res = q.upsert(swap, queue);
        STATE.has_swaps.store(!q.is_empty(), Ordering::Release);
        res
    };
    if changed {
        log!(
            "video: the Direct3D 12 swap chain presents on another queue now; the overlay and copies follow it"
        );
    }
    if let Some(old) = old {
        release(old);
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
    vcall!(queue, 1, fn() -> u32);
    Some(QueueRef(queue))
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
        release(queue);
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
        STATE.has_queues.store(!q.is_empty(), Ordering::Release);
        out
    } else {
        Vec::new()
    };
    STATE.clear_ignored();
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
/// `queues`.
pub fn queue_of(device: usize) -> Option<QueueRef> {
    if !STATE.has_queues.load(Ordering::Acquire) {
        return None;
    }
    let q = crate::sys::lock(&STATE.queues);
    let queue = q.first_for_device(device)?;
    vcall!(queue, 1, fn() -> u32);
    Some(QueueRef(queue))
}

/// Whether a direct queue of `device` has been seen yet.
pub fn queue_known(device: usize) -> bool {
    STATE.has_queues.load(Ordering::Acquire) && crate::sys::lock(&STATE.queues).has_device(device)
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
        let create_ptr = com::proc(com::load("d3d11.dll"), c"D3D11On12CreateDevice")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_queue_table_inserts_evicts_oldest_and_forgets_device() {
        let mut table = DirectQueueTable::new();
        for i in 1..=MAX_QUEUES {
            let dev = if i <= 2 { 0xD1 } else { 0xD2 };
            assert_eq!(table.insert(0x100 + i, dev), None);
        }
        // Duplicate insert is a no-op.
        assert_eq!(table.insert(0x101, 0xD1), None);
        assert_eq!(table.first_for_device(0xD1), Some(0x101));
        assert!(table.has_device(0xD1));

        // Exceeding MAX_QUEUES evicts the oldest queue (0x101).
        assert_eq!(table.insert(0x200, 0xD3), Some(0x101));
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
