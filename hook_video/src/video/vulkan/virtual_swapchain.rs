//! Zero-copy virtual Vulkan swapchain for native Windows split-screen.
//!
//! Instead of creating a real WSI swapchain on the cloaked game window plus a second
//! shared capture ring and running a full-resolution `vkCmdCopyImage` on every
//! `vkQueuePresentKHR`, a virtual swapchain allocates `SLOTS` shared `ID3D11Texture2D`
//! textures via `D3d11Ring` and imports them directly as `VkImage`s with the game's
//! requested format and usage. On `vkQueuePresentKHR`, PeerParty draws the in-game
//! overlay if visible, transitions the image and releases queue-family ownership to
//! `VK_QUEUE_FAMILY_EXTERNAL` while signalling the shared `ID3D11Fence` (imported as a
//! Vulkan timeline semaphore) in a single `vkQueueSubmit`, publishes `(generation, slot,
//! fence_value)` to `RingHeader`, paces the frame, and skips the real WSI present.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_base::sync::traced::Mutex;
use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::vk_ffi::{
    VK_SEMAPHORE_WAIT_ANY_BIT, VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
};
#[cfg(test)]
pub(super) use peerparty_vk_proto::vk_swapchain::is_virtual_swapchain_enabled_val;
pub(super) use peerparty_vk_proto::vk_swapchain::{
    SlotState, VIRTUAL_SWAPCHAIN_HANDLE_BASE, copy_swapchain_images, is_virtual_swapchain_enabled,
    pick_virtual_slot, present_barrier_masks,
};
use peerparty_vk_proto::vk_swapchain::{
    VirtualSwapchainGeometry, extract_image_format_list, is_virtual_swapchain_geometry_eligible,
    present_release_src_queue_family,
};

use super::super::capture::{self, D3d11Ring};
use super::*;

static NEXT_VIRTUAL_HANDLE: AtomicU64 = AtomicU64::new(VIRTUAL_SWAPCHAIN_HANDLE_BASE);

/// Fast-path flag indicating at least one virtual Vulkan swapchain is alive.
pub(super) static HAS_VIRTUAL_SWAPCHAIN: AtomicBool = AtomicBool::new(false);
/// Fixed inline slot count for lock-free per-`VkQueue` submit lock lookups.
/// Most Vulkan devices expose 1-4 queues (graphics, async compute, transfer);
/// any additional simultaneously live queues spill into `OVERFLOW_QUEUE_SUBMIT_LOCKS`.
pub(super) const FAST_QUEUE_SLOTS: usize = 8;

/// Cache-line aligned slot so independent queues (e.g. graphics vs. async compute)
/// do not false-share lock state on the submit hot path.
#[repr(align(64))]
struct FastQueueLockSlot {
    /// `0` means empty; any non-zero value is a live `VkQueue` handle.
    key: AtomicUsize,
    lock: Mutex<()>,
}

impl FastQueueLockSlot {
    const fn empty() -> Self {
        Self {
            key: AtomicUsize::new(0),
            lock: Mutex::new("video.vk.queue_submit", ()),
        }
    }
}

/// Per-`VkQueue` mutex table serializing queue submissions on the same queue while a
/// virtual swapchain is active so `vkAcquireNextImageKHR`'s empty sync submit and
/// virtual present submits never race with the game's `vkQueueSubmit*` on that queue,
/// without serializing independent queues (e.g. async compute/transfer vs. graphics).
///
/// Hot-path lookups scan this fixed array lock-free (`Acquire`); mutations (cold
/// registration and `vkDestroyDevice` cleanup) serialize under
/// `OVERFLOW_QUEUE_SUBMIT_LOCKS.write()` so a queue can never claim two slots.
static FAST_QUEUE_SUBMIT_LOCKS: [FastQueueLockSlot; FAST_QUEUE_SLOTS] =
    [const { FastQueueLockSlot::empty() }; FAST_QUEUE_SLOTS];

/// Overflow map for devices with more than `FAST_QUEUE_SLOTS` simultaneously active
/// queues (and for the `queue == 0` sentinel edge case), whose write lock also
/// serializes mutations to `FAST_QUEUE_SUBMIT_LOCKS`.
static OVERFLOW_QUEUE_SUBMIT_LOCKS: LazyLock<RwLock<HashMap<usize, Arc<Mutex<()>>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

enum QueueSubmitLock {
    Fast(&'static Mutex<()>),
    Overflow(Arc<Mutex<()>>),
}

thread_local! {
    static IN_INTERNAL_SUBMIT: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn in_internal_submit() -> bool {
    IN_INTERNAL_SUBMIT.with(Cell::get)
}

#[inline]
fn fast_queue_submit_lock(queue: usize) -> Option<&'static Mutex<()>> {
    if queue == 0 {
        return None;
    }
    for slot in &FAST_QUEUE_SUBMIT_LOCKS {
        if slot.key.load(Ordering::Acquire) == queue {
            return Some(&slot.lock);
        }
    }
    None
}

#[cfg(test)]
pub(super) fn is_in_fast_queue_table(queue: usize) -> bool {
    fast_queue_submit_lock(queue).is_some()
}

fn register_queue_submit_lock(queue: usize) -> QueueSubmitLock {
    let mut overflow = OVERFLOW_QUEUE_SUBMIT_LOCKS.write();
    if queue != 0 {
        for slot in &FAST_QUEUE_SUBMIT_LOCKS {
            if slot.key.load(Ordering::Relaxed) == queue {
                return QueueSubmitLock::Fast(&slot.lock);
            }
        }
    }
    if let Some(lock) = overflow.get(&queue) {
        return QueueSubmitLock::Overflow(Arc::clone(lock));
    }
    if queue != 0 {
        for slot in &FAST_QUEUE_SUBMIT_LOCKS {
            if slot.key.load(Ordering::Relaxed) == 0 {
                slot.key.store(queue, Ordering::Release);
                return QueueSubmitLock::Fast(&slot.lock);
            }
        }
    }
    let lock = Arc::new(Mutex::new("video.vk.queue_submit", ()));
    overflow.insert(queue, Arc::clone(&lock));
    QueueSubmitLock::Overflow(lock)
}

pub(super) fn ensure_queue_submit_lock(queue: usize) {
    if fast_queue_submit_lock(queue).is_some() {
        return;
    }
    if OVERFLOW_QUEUE_SUBMIT_LOCKS.read().contains_key(&queue) {
        return;
    }
    let _ = register_queue_submit_lock(queue);
}

pub(super) fn forget_queue_submit_locks(queues: &[usize]) {
    if queues.is_empty() {
        return;
    }
    let mut overflow = OVERFLOW_QUEUE_SUBMIT_LOCKS.write();
    for &q in queues {
        let mut cleared_fast = false;
        if q != 0 {
            for slot in &FAST_QUEUE_SUBMIT_LOCKS {
                if slot.key.load(Ordering::Relaxed) == q {
                    slot.key.store(0, Ordering::Release);
                    cleared_fast = true;
                    break;
                }
            }
        }
        if !cleared_fast {
            overflow.remove(&q);
        }
    }
}

#[cold]
fn queue_submit_lock_slow(queue: usize) -> QueueSubmitLock {
    if let Some(lock) = OVERFLOW_QUEUE_SUBMIT_LOCKS.read().get(&queue) {
        return QueueSubmitLock::Overflow(Arc::clone(lock));
    }
    register_queue_submit_lock(queue)
}

pub(super) fn with_queue_submit_lock<R>(queue: usize, f: impl FnOnce() -> R) -> R {
    if let Some(lock) = fast_queue_submit_lock(queue) {
        let _qguard = crate::sys::lock(lock);
        let _internal = InternalSubmitGuard::enter();
        return f();
    }
    match queue_submit_lock_slow(queue) {
        QueueSubmitLock::Fast(lock) => {
            let _qguard = crate::sys::lock(lock);
            let _internal = InternalSubmitGuard::enter();
            f()
        }
        QueueSubmitLock::Overflow(lock) => {
            let _qguard = crate::sys::lock(lock.as_ref());
            let _internal = InternalSubmitGuard::enter();
            f()
        }
    }
}

struct InternalSubmitGuard(bool);

impl InternalSubmitGuard {
    fn enter() -> Self {
        let prev = IN_INTERNAL_SUBMIT.with(|c| c.replace(true));
        Self(prev)
    }
}

impl Drop for InternalSubmitGuard {
    fn drop(&mut self) {
        IN_INTERNAL_SUBMIT.with(|c| c.set(self.0));
    }
}

const SLOT_WAIT_CAP_MS: u64 = 20;
const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
const D3D11_BIND_UNORDERED_ACCESS: u32 = 0x80;

/// Fast gate before checking device/descriptor eligibility.
pub(super) fn should_try() -> bool {
    is_virtual_swapchain_enabled()
        && !crate::sys::wine::is_wine()
        && capture::wanted()
        && !capture::pixels()
}

/// Returns `true` when `info` describes a standard 2D swapchain that can be backed directly
/// by a `SLOTS`-image `D3d11Ring` imported into Vulkan without losing required semantics.
pub(super) fn is_eligible_info(info: &SwapchainInfo) -> bool {
    if vkcapture::twin(info.format).is_none() {
        return false;
    }
    is_virtual_swapchain_geometry_eligible(VirtualSwapchainGeometry {
        width: info.width,
        height: info.height,
        array_layers: info.layers,
        min_image_count: info.min_images,
        image_usage: info.usage,
        flags: info.flags,
        sharing_mode: info.sharing,
        queue_family_index_count: info.family_count,
        has_queue_family_indices: info.families != 0,
    })
}

/// D3D11 bind flags for virtual swapchain backing textures matching `vk_usage`.
pub(super) fn d3d11_bind_flags(vk_usage: u32) -> u32 {
    let mut bind = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
    if vk_usage & VK_IMAGE_USAGE_STORAGE_BIT != 0 {
        bind |= D3D11_BIND_UNORDERED_ACCESS;
    }
    bind
}

/// Vulkan image usage flags for imported virtual swapchain images: preserves the game's
/// requested usage and ensures `COLOR_ATTACHMENT_BIT` so the in-game overlay can draw.
pub(super) fn virtual_image_usage(vk_usage: u32) -> u32 {
    vk_usage | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
}

/// Updates `HAS_VIRTUAL_SWAPCHAIN` from `world.virtual_swaps`.
pub(super) fn sync_has_virtual_swapchain(world: &World) {
    HAS_VIRTUAL_SWAPCHAIN.store(!world.virtual_swaps.is_empty(), Ordering::Release);
}

/// Zero-copy virtual Vulkan swapchain backed directly by `D3d11Ring` shared textures and
/// an imported `ID3D11Fence` timeline semaphore.
pub(super) struct VirtualSwapchain {
    pub(super) dev: usize,
    ring: D3d11Ring,
    /// Per slot: `(VkImage, VkDeviceMemory)`.
    images: Vec<(u64, u64)>,
    /// Imported `D3d11Ring::content_handle()` Vulkan timeline semaphore.
    content_sem: u64,
    /// Imported `D3d11Ring::release_handle()` Vulkan timeline semaphore (optional; enables
    /// event-driven `vkWaitSemaphores` in `vkAcquireNextImageKHR`).
    release_sem: u64,
    image_usage: u32,
    is_concurrent: bool,
    retired: bool,
    reported_epoch: u64,
    present_queue: Option<usize>,
    /// Command pool and per-slot `(cmd, fence, done_sem)` on the presenting queue family.
    cmd_pool: Option<(u32, u64)>,
    cmd_entries: Vec<(usize, u64, u64)>,
    slots: [SlotState; SLOTS],
    next_idx: usize,
}

unsafe impl Send for VirtualSwapchain {}

impl VirtualSwapchain {
    /// Attempts to create a virtual swapchain on `dev` for `info`. Returns
    /// `Some((synthetic_handle, imported_vk_images))` on success, or `None` to fall back
    /// cleanly to a real WSI swapchain.
    pub(super) fn try_create(
        world: &mut World,
        dev: usize,
        info: &SwapchainInfo,
    ) -> Option<(u64, Vec<u64>)> {
        if !is_eligible_info(info) {
            return None;
        }
        let (dxgi, _) = vkcapture::twin(info.format)?;
        let d = world.devices.get_mut(&dev)?;
        if !d
            .capture
            .as_ref()
            .is_some_and(vkcapture::VkCapture::can_virtual)
        {
            return None;
        }
        if d.funcs.is_none() {
            d.funcs = super::funcs(dev);
        }
        let fx = d.funcs.as_ref()?;
        let phys = d.phys;
        let cap = d.capture.as_mut()?;
        let d3d_dev = cap.ensure_private()?;
        let more = cap.ensure_more(dev)?;
        if more.win32_props.is_none() || more.import_sem_win32.is_none() {
            return None;
        }

        let d3d_bind = d3d11_bind_flags(info.usage);
        let mut ring = D3d11Ring::new(d3d_dev, info.width, info.height, dxgi, d3d_bind)?;
        ring.color_space = vkcapture::dxgi_color_space(info.color_space);

        let mutable = info.flags & VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR != 0;
        let img_flags = if mutable {
            VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT
        } else {
            0
        };
        let view_formats = if mutable {
            unsafe { extract_image_format_list(info.next as *const c_void) }
        } else {
            Vec::new()
        };
        let queue_families: Vec<u32> = if info.sharing == 1 {
            let count = (info.family_count as usize).min(16);
            let ptr = info.families as *const u32;
            (0..count).map(|i| unsafe { *ptr.add(i) }).collect()
        } else {
            Vec::new()
        };
        let usage = virtual_image_usage(info.usage);

        let mut images = Vec::with_capacity(SLOTS);
        for slot in 0..SLOTS {
            match vkcapture::import_image(
                fx,
                more,
                dev,
                phys,
                ring.handle(slot) as usize,
                info.width,
                info.height,
                info.format,
                img_flags,
                usage,
                info.sharing,
                &queue_families,
                &view_formats,
            ) {
                Some(im) => images.push(im),
                None => {
                    for (img, mem) in images {
                        unsafe {
                            (fx.destroy_image)(dev, img, 0);
                            (fx.free_mem)(dev, mem, 0);
                        }
                    }
                    log!(
                        "video: virtual Vulkan swapchain image import failed (format {}, usage {usage:#x}); falling back",
                        info.format
                    );
                    return None;
                }
            }
        }

        let Some(content_sem) =
            vkcapture::import_fence(fx, more, dev, ring.content_handle() as usize)
        else {
            for (img, mem) in images {
                unsafe {
                    (fx.destroy_image)(dev, img, 0);
                    (fx.free_mem)(dev, mem, 0);
                }
            }
            log!("video: virtual Vulkan swapchain timeline fence import failed; falling back");
            return None;
        };
        let release_sem =
            vkcapture::import_fence(fx, more, dev, ring.release_handle() as usize).unwrap_or(0);

        let mut reported_epoch = 0u64;
        if capture::enabled() {
            ring.report("vulkan");
            reported_epoch = capture::epoch();
        }

        let vk_images: Vec<u64> = images.iter().map(|&(img, _)| img).collect();
        let handle = NEXT_VIRTUAL_HANDLE.fetch_add(1, Ordering::Relaxed);
        let vsc = VirtualSwapchain {
            dev,
            ring,
            images,
            content_sem,
            release_sem,
            image_usage: usage,
            is_concurrent: info.sharing == 1,
            retired: false,
            reported_epoch,
            present_queue: None,
            cmd_pool: None,
            cmd_entries: Vec::new(),
            slots: [SlotState::default(); SLOTS],
            next_idx: 0,
        };
        world.virtual_swaps.insert(handle, vsc);
        sync_has_virtual_swapchain(world);
        log!(
            "video: created zero-copy virtual Vulkan swapchain 0x{handle:x} ({}x{}, format {}, usage {usage:#x}, {SLOTS} slots)",
            info.width,
            info.height,
            info.format,
        );
        Some((handle, vk_images))
    }

    pub(super) fn retire(&mut self) {
        self.retired = true;
    }

    pub(super) fn vk_images(&self) -> Vec<u64> {
        self.images.iter().map(|&(img, _)| img).collect()
    }

    fn ensure_reported(&mut self) {
        if !capture::enabled() {
            return;
        }
        let ep = capture::epoch();
        if self.reported_epoch == ep {
            return;
        }
        self.ring.report("vulkan");
        self.reported_epoch = ep;
    }

    fn reclaim_gpu_slots(&mut self, fx: &Funcs) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.gpu_pending
                && let Some(&(_, fence, _)) = self.cmd_entries.get(i)
                && unsafe { (fx.wait_fences)(self.dev, 1, &fence, 1, 0) } == 0
            {
                slot.gpu_pending = false;
            }
        }
    }

    fn ensure_cmd_pool(&mut self, fx: &Funcs, family: u32) -> bool {
        if self.cmd_pool.is_some_and(|(f, _)| f == family) {
            return true;
        }
        if let Some((_, old_pool)) = self.cmd_pool.take() {
            let fences: Vec<u64> = self.cmd_entries.iter().map(|e| e.1).collect();
            if !fences.is_empty() {
                unsafe {
                    (fx.wait_fences)(
                        self.dev,
                        fences.len() as u32,
                        fences.as_ptr(),
                        1,
                        1_000_000_000,
                    )
                };
            }
            for slot in &mut self.slots {
                slot.gpu_pending = false;
            }
            destroy_ring(
                fx,
                self.dev,
                old_pool,
                std::mem::take(&mut self.cmd_entries),
            );
        }
        let Some((pool, entries, _)) = command_ring(fx, self.dev, family, SLOTS, false) else {
            return false;
        };
        self.cmd_pool = Some((family, pool));
        self.cmd_entries = entries;
        true
    }

    /// Destroys all Vulkan resources owned by this virtual swapchain (after waiting for any
    /// in-flight present submits) and drops its `D3d11Ring`.
    pub(super) fn destroy(mut self, fx: &Funcs, dev: usize) {
        let pending_fences: Vec<u64> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                s.gpu_pending
                    .then(|| self.cmd_entries.get(i).map(|e| e.1))
                    .flatten()
            })
            .collect();
        if !pending_fences.is_empty() {
            unsafe {
                (fx.wait_fences)(
                    dev,
                    pending_fences.len() as u32,
                    pending_fences.as_ptr(),
                    1,
                    1_000_000_000,
                )
            };
        }
        if let Some((_, pool)) = self.cmd_pool.take() {
            destroy_ring(fx, dev, pool, std::mem::take(&mut self.cmd_entries));
        }
        if self.content_sem != 0 {
            unsafe { (fx.destroy_semaphore)(dev, self.content_sem, 0) };
            self.content_sem = 0;
        }
        if self.release_sem != 0 {
            unsafe { (fx.destroy_semaphore)(dev, self.release_sem, 0) };
            self.release_sem = 0;
        }
        for (img, mem) in self.images.drain(..) {
            unsafe {
                (fx.destroy_image)(dev, img, 0);
                (fx.free_mem)(dev, mem, 0);
            }
        }
    }
}

/// Handles `vkGetSwapchainImagesKHR` when `swapchain` is virtual. Returns `None` if
/// `swapchain` is a real WSI swapchain.
pub(super) unsafe fn get_images(
    swapchain: u64,
    p_count: *mut u32,
    p_images: *mut u64,
) -> Option<i32> {
    if !HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
        return None;
    }
    let images = {
        let w = crate::sys::lock(&WORLD);
        w.virtual_swaps.get(&swapchain)?.vk_images()
    };
    Some(unsafe { copy_swapchain_images(&images, p_count, p_images) })
}

/// Handles `vkAcquireNextImageKHR` / `vkAcquireNextImage2KHR` when `swapchain` is virtual.
/// Returns `None` if `swapchain` is a real WSI swapchain.
pub(super) unsafe fn acquire(
    dev: usize,
    swapchain: u64,
    timeout: u64,
    semaphore: u64,
    fence: u64,
    out_index: *mut u32,
) -> Option<i32> {
    if !HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
        return None;
    }
    {
        let w = crate::sys::lock(&WORLD);
        if !w.virtual_swaps.contains_key(&swapchain) {
            return None;
        }
    }
    if out_index.is_null() {
        return Some(VK_ERROR_INITIALIZATION_FAILED);
    }

    let start = Instant::now();
    let cap_deadline = start + Duration::from_millis(SLOT_WAIT_CAP_MS);
    let deadline = if timeout == 0 || timeout == u64::MAX {
        None
    } else {
        start.checked_add(Duration::from_nanos(timeout))
    };
    let mut reading_yields = 0u32;

    let (slot_idx, signal_queue, default_family, submit_fn) = loop {
        enum AcquireAttempt {
            Picked(
                usize,
                Option<usize>,
                Option<u32>,
                unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
            ),
            Wait {
                wait_info: capture::SlotWaitInfo,
                release_sem: u64,
                wait_semaphores: Option<
                    unsafe extern "system" fn(
                        usize,
                        *const vkcapture::SemaphoreWaitInfo,
                        u64,
                    ) -> i32,
                >,
                allow_busy_fallback: bool,
            },
        }

        let attempt = {
            let mut w = crate::sys::lock(&WORLD);
            let world = &mut *w;
            let Some(vsc) = world.virtual_swaps.get_mut(&swapchain) else {
                return Some(VK_ERROR_OUT_OF_DATE_KHR);
            };
            if vsc.retired || capture::pixels() {
                return Some(VK_ERROR_OUT_OF_DATE_KHR);
            }
            let Some(d) = world.devices.get_mut(&dev) else {
                return Some(VK_ERROR_OUT_OF_DATE_KHR);
            };
            if d.funcs.is_none() {
                d.funcs = super::funcs(dev);
            }
            let Some(fx) = d.funcs.as_ref() else {
                return Some(VK_ERROR_OUT_OF_DATE_KHR);
            };
            vsc.reclaim_gpu_slots(fx);

            let live = capture::compositor_live();
            let generation = vsc.ring.generation;
            let released = vsc.ring.released();
            let allow_busy_fallback =
                timeout > 0 && start.elapsed() >= Duration::from_millis(SLOT_WAIT_CAP_MS);
            if let Some(idx) =
                pick_virtual_slot(&vsc.slots, vsc.next_idx, live, allow_busy_fallback, |s| {
                    capture::is_slot_busy_for(generation, s, released)
                })
            {
                vsc.slots[idx].acquired = true;
                vsc.next_idx = (idx + 1) % SLOTS;
                let queue = vsc.present_queue.or_else(|| {
                    world
                        .queues
                        .iter()
                        .find(|(_, (qdev, _))| *qdev == dev)
                        .map(|(&q, _)| q)
                });
                AcquireAttempt::Picked(idx, queue, d.default_queue_family, fx.submit)
            } else {
                let wait_info = if live && !allow_busy_fallback {
                    let slots = vsc.slots;
                    capture::slot_wait_info_for(
                        generation,
                        SLOTS,
                        |s| !slots[s].acquired && !slots[s].gpu_pending,
                        released,
                    )
                } else {
                    capture::SlotWaitInfo::default()
                };
                let wait_semaphores = d
                    .capture
                    .as_ref()
                    .and_then(|c| c.more.as_ref())
                    .and_then(|m| m.wait_semaphores);
                AcquireAttempt::Wait {
                    wait_info,
                    release_sem: vsc.release_sem,
                    wait_semaphores,
                    allow_busy_fallback,
                }
            }
        };

        let (wait_info, release_sem, wait_semaphores, allow_busy_fallback) = match attempt {
            AcquireAttempt::Picked(idx, queue, fam, submit) => break (idx, queue, fam, submit),
            AcquireAttempt::Wait {
                wait_info,
                release_sem,
                wait_semaphores,
                allow_busy_fallback,
            } => (wait_info, release_sem, wait_semaphores, allow_busy_fallback),
        };
        if timeout == 0 {
            return Some(VK_NOT_READY);
        }
        let now = Instant::now();
        if deadline.is_some_and(|d| now >= d) {
            return Some(VK_TIMEOUT);
        }
        if !allow_busy_fallback
            && let Some(target_val) = wait_info.min_release_fence
            && release_sem != 0
            && let Some(wait_fn) = wait_semaphores
        {
            let wait_until = deadline.map_or(cap_deadline, |d| d.min(cap_deadline));
            let rem_ns = wait_until
                .saturating_duration_since(now)
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64;
            if rem_ns > 0 {
                reading_yields = 0;
                let info = vkcapture::SemaphoreWaitInfo {
                    s_type: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
                    next: 0,
                    flags: VK_SEMAPHORE_WAIT_ANY_BIT,
                    semaphore_count: 1,
                    semaphores: &release_sem,
                    values: &target_val,
                };
                let res = unsafe { wait_fn(dev, &info, rem_ns) };
                if res == VK_SUCCESS || res == VK_TIMEOUT {
                    continue;
                }
            }
        }
        if wait_info.has_reading_only && reading_yields < 4 {
            reading_yields += 1;
            std::thread::yield_now();
        } else {
            let max_sleep = Duration::from_millis(1);
            let sleep_dur = deadline.map_or(max_sleep, |d| {
                max_sleep.min(d.saturating_duration_since(Instant::now()))
            });
            if !sleep_dur.is_zero() {
                std::thread::sleep(sleep_dur);
            }
        }
    };

    if semaphore != 0 || fence != 0 {
        let queue = match signal_queue {
            Some(q) if q != 0 => q,
            _ => {
                let mut q = 0usize;
                if let Some(fam) = default_family {
                    let get_q_pfn = real_for(Some(dev), |r| r.get_queue);
                    if get_q_pfn != 0 {
                        let get_q: GetQueue = unsafe { std::mem::transmute(get_q_pfn) };
                        unsafe { get_q(dev, fam, 0, &mut q) };
                        if q != 0 {
                            note_queue(&mut q, dev, fam);
                        }
                    }
                }
                q
            }
        };
        if queue == 0 {
            let mut w = crate::sys::lock(&WORLD);
            if let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) {
                vsc.slots[slot_idx].acquired = false;
            }
            return Some(VK_ERROR_INITIALIZATION_FAILED);
        }
        let submit_info = SubmitInfo {
            s_type: 4,
            next: 0,
            wait_count: 0,
            waits: std::ptr::null(),
            stages: std::ptr::null(),
            cmd_count: 0,
            cmds: std::ptr::null(),
            signal_count: u32::from(semaphore != 0),
            signals: if semaphore != 0 {
                &semaphore
            } else {
                std::ptr::null()
            },
        };
        let sync_res = with_queue_submit_lock(queue, || {
            if semaphore != 0 {
                unsafe { submit_fn(queue, 1, &submit_info, fence) }
            } else {
                unsafe { submit_fn(queue, 0, std::ptr::null(), fence) }
            }
        });
        if sync_res != VK_SUCCESS {
            let mut w = crate::sys::lock(&WORLD);
            if let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) {
                vsc.slots[slot_idx].acquired = false;
            }
            return Some(sync_res);
        }
    }

    unsafe { *out_index = slot_idx as u32 };
    Some(VK_SUCCESS)
}

/// Pre-checks whether `swapchain`/`slot_idx` is still active and eligible for virtual
/// presentation before the overlay draws into it. When retired or pixel mode toggled on,
/// clears `acquired` so the caller can return `VK_ERROR_OUT_OF_DATE_KHR` without drawing
/// or consuming the game's wait semaphores.
pub(super) fn check_presentable(swapchain: u64, slot_idx: usize) -> bool {
    let mut w = crate::sys::lock(&WORLD);
    let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) else {
        return false;
    };
    if slot_idx >= SLOTS {
        return false;
    }
    if vsc.retired || capture::pixels() {
        vsc.slots[slot_idx].acquired = false;
        return false;
    }
    true
}

struct PresentPrep {
    dev: usize,
    family: u32,
    image: u64,
    cmd: usize,
    fence: u64,
    done_sem: u64,
    content_sem: u64,
    image_usage: u32,
    is_concurrent: bool,
    gpu_pending: bool,
    generation: u32,
    ready: u64,
    wait_fences: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32,
    reset_fences: unsafe extern "system" fn(usize, u32, *const u64) -> i32,
    reset_cmd: unsafe extern "system" fn(usize, u32) -> i32,
    begin: unsafe extern "system" fn(usize, *const BeginInfo) -> i32,
    barrier: unsafe extern "system" fn(
        usize,
        u32,
        u32,
        u32,
        u32,
        usize,
        u32,
        usize,
        u32,
        *const ImageBarrier,
    ),
    end: unsafe extern "system" fn(usize) -> i32,
    submit: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
}

/// Presents one virtual swapchain slot: transitions `PRESENT_SRC_KHR -> GENERAL`, releases
/// queue-family ownership to `VK_QUEUE_FAMILY_EXTERNAL`, signals the shared `ID3D11Fence`
/// timeline semaphore in a single `vkQueueSubmit`, and publishes `(generation, slot, ready)`
/// to `RingHeader`. Returns `(VkResult, Option<done_semaphore_to_carry>)`.
pub(super) fn present_slot(
    queue: usize,
    swapchain: u64,
    slot_idx: usize,
    wait_count: u32,
    waits: *const u64,
    need_signal_sem: bool,
) -> (i32, Option<u64>) {
    let prep = {
        let mut w = crate::sys::lock(&WORLD);
        let Some(&(dev, family)) = w.queues.get(&queue) else {
            return (VK_ERROR_OUT_OF_DATE_KHR, None);
        };
        let world = &mut *w;
        let Some(vsc) = world.virtual_swaps.get_mut(&swapchain) else {
            return (VK_ERROR_OUT_OF_DATE_KHR, None);
        };
        if slot_idx >= SLOTS {
            return (VK_ERROR_OUT_OF_DATE_KHR, None);
        }
        if vsc.retired || capture::pixels() {
            vsc.slots[slot_idx].acquired = false;
            return (VK_ERROR_OUT_OF_DATE_KHR, None);
        }
        vsc.ensure_reported();
        vsc.present_queue = Some(queue);
        let Some(d) = world.devices.get_mut(&dev) else {
            vsc.slots[slot_idx].acquired = false;
            return (VK_ERROR_OUT_OF_DATE_KHR, None);
        };
        if d.funcs.is_none() {
            d.funcs = super::funcs(dev);
        }
        let Some(fx) = d.funcs.as_ref() else {
            vsc.slots[slot_idx].acquired = false;
            return (VK_ERROR_OUT_OF_DATE_KHR, None);
        };
        if !vsc.ensure_cmd_pool(fx, family) {
            vsc.slots[slot_idx].acquired = false;
            return (VK_ERROR_OUT_OF_DATE_KHR, None);
        }
        let (cmd, fence, done_sem) = vsc.cmd_entries[slot_idx];
        let image = vsc.images[slot_idx].0;
        let ready = vsc.ring.next_content_value();
        PresentPrep {
            dev,
            family,
            image,
            cmd,
            fence,
            done_sem,
            content_sem: vsc.content_sem,
            image_usage: vsc.image_usage,
            is_concurrent: vsc.is_concurrent,
            gpu_pending: vsc.slots[slot_idx].gpu_pending,
            generation: vsc.ring.generation,
            ready,
            wait_fences: fx.wait_fences,
            reset_fences: fx.reset_fences,
            reset_cmd: fx.reset_cmd,
            begin: fx.begin,
            barrier: fx.barrier,
            end: fx.end,
            submit: fx.submit,
        }
    };

    if prep.gpu_pending
        && unsafe { (prep.wait_fences)(prep.dev, 1, &prep.fence, 1, 1_000_000_000) } != VK_SUCCESS
    {
        let mut w = crate::sys::lock(&WORLD);
        if let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) {
            vsc.slots[slot_idx].acquired = false;
        }
        return (VK_ERROR_OUT_OF_DATE_KHR, None);
    }

    let (src_stage, src_access) = present_barrier_masks(prep.image_usage);
    let bar = ImageBarrier {
        s_type: 45,
        next: 0,
        src_access,
        dst_access: 0,
        old_layout: vkcapture::PRESENT_SRC,
        new_layout: vkcapture::GENERAL,
        src_family: present_release_src_queue_family(prep.is_concurrent, prep.family),
        dst_family: vkcapture::QUEUE_FAMILY_EXTERNAL,
        image: prep.image,
        aspect: 1,
        base_mip: 0,
        mips: 1,
        base_layer: 0,
        layers: 1,
    };

    let actual_wait_count = if waits.is_null() { 0 } else { wait_count };
    let (short, long);
    let stages: &[u32] = if actual_wait_count <= 16 {
        short = [src_stage; 16];
        &short[..actual_wait_count as usize]
    } else {
        long = vec![src_stage; actual_wait_count as usize];
        &long
    };

    let signals_two = [prep.done_sem, prep.content_sem];
    let signal_values_two = [0u64, prep.ready];
    let signals_one = [prep.content_sem];
    let signal_values_one = [prep.ready];
    let (signal_count, signals_ptr, signal_values_ptr) = if need_signal_sem {
        (2u32, signals_two.as_ptr(), signal_values_two.as_ptr())
    } else {
        (1u32, signals_one.as_ptr(), signal_values_one.as_ptr())
    };

    let tl = vkcapture::TimelineSubmitInfo {
        s_type: 1000207003,
        next: 0,
        wait_count: 0,
        wait_values: std::ptr::null(),
        signal_count,
        signal_values: signal_values_ptr,
    };
    let submit = SubmitInfo {
        s_type: 4,
        next: &tl as *const vkcapture::TimelineSubmitInfo as usize,
        wait_count: actual_wait_count,
        waits: if actual_wait_count > 0 {
            waits
        } else {
            std::ptr::null()
        },
        stages: if actual_wait_count > 0 {
            stages.as_ptr()
        } else {
            std::ptr::null()
        },
        cmd_count: 1,
        cmds: &prep.cmd,
        signal_count,
        signals: signals_ptr,
    };

    let submit_ok = with_queue_submit_lock(queue, || {
        let begin = BeginInfo {
            s_type: 42,
            next: 0,
            flags: 0x1,
            inheritance: 0,
        };
        let ok = unsafe {
            (prep.reset_fences)(prep.dev, 1, &prep.fence) == VK_SUCCESS
                && (prep.reset_cmd)(prep.cmd, 0) == VK_SUCCESS
                && (prep.begin)(prep.cmd, &begin) == VK_SUCCESS
        };
        if ok {
            unsafe {
                (prep.barrier)(
                    prep.cmd,
                    src_stage,
                    VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
                    0,
                    0,
                    0,
                    0,
                    0,
                    1,
                    &bar,
                );
            }
            unsafe {
                (prep.end)(prep.cmd) == VK_SUCCESS
                    && (prep.submit)(queue, 1, &submit, prep.fence) == VK_SUCCESS
            }
        } else {
            false
        }
    });

    {
        let mut w = crate::sys::lock(&WORLD);
        if let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) {
            vsc.slots[slot_idx].acquired = false;
            if submit_ok {
                vsc.slots[slot_idx].gpu_pending = true;
            }
        }
    }

    if !submit_ok {
        crate::log_throttled!(3, |n| log!(
            "video: virtual Vulkan swapchain present submit failed (call {n})"
        ));
        return (VK_ERROR_OUT_OF_DATE_KHR, None);
    }

    if capture::enabled() {
        capture::publish(prep.generation, slot_idx, prep.ready);
    }
    (VK_SUCCESS, need_signal_sem.then_some(prep.done_sem))
}
