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
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::swapchain_lifecycle::{
    AcquireAttempt, AcquireDriver, CommandPoolBackend, PresentBarrierBackend, PresentSlotPlan,
    PresentVirtualOutcome, SLOT_WAIT_CAP_MS, SwapchainExtent, SwapchainStatus,
    VirtualSwapchainCore, capped_wait_timeout_ns, drive_acquire, should_allow_busy_fallback,
    submit_present_release,
};
use peerparty_vk_proto::vk_dispatch::{FAST_QUEUE_SLOTS, FastQueueFns, FastQueueSubmitTable};
use peerparty_vk_proto::vk_ffi::{
    VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, VK_SEMAPHORE_WAIT_ANY_BIT,
    VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
};
use peerparty_vk_proto::vk_swapchain::{
    PresentReleaseBarrier, PresentWaitStages, VirtualHandleAllocator, VirtualSwapchainGeometry,
    copy_swapchain_images, empty_signal_raw_submit_info, extract_virtual_image_params,
    is_virtual_swapchain_eligible, is_virtual_swapchain_enabled_val,
    virtual_image_usage as proto_virtual_image_usage,
};

use super::super::capture::{self, D3d11Ring};
use super::*;

static NEXT_VIRTUAL_HANDLE: VirtualHandleAllocator = VirtualHandleAllocator::new();

/// Fast-path flag indicating at least one virtual Vulkan swapchain is alive.
pub(super) static HAS_VIRTUAL_SWAPCHAIN: AtomicBool = AtomicBool::new(false);

/// Shared lock-free per-`VkQueue` submit-lock table serializing queue submissions on the
/// same queue while a virtual swapchain is active so `vkAcquireNextImageKHR`'s empty sync
/// submit and virtual present submits never race with the game's `vkQueueSubmit*` on that
/// queue, without serializing independent queues (e.g. async compute/transfer vs. graphics).
static QUEUE_SUBMIT_LOCKS: FastQueueSubmitTable<FAST_QUEUE_SLOTS> = FastQueueSubmitTable::new();

thread_local! {
    static IN_INTERNAL_SUBMIT: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn in_internal_submit() -> bool {
    IN_INTERNAL_SUBMIT.with(Cell::get)
}

pub(super) fn ensure_queue_submit_lock(queue: usize) {
    QUEUE_SUBMIT_LOCKS.ensure(queue, 0, false, FastQueueFns::default());
}

pub(super) fn forget_queue_submit_locks(queues: &[usize]) {
    QUEUE_SUBMIT_LOCKS.remove_queues(queues);
}

pub(super) fn with_queue_submit_lock<R>(queue: usize, f: impl FnOnce() -> R) -> R {
    QUEUE_SUBMIT_LOCKS.with_lock(queue, || {
        let _internal = InternalSubmitGuard::enter();
        f()
    })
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

const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
const D3D11_BIND_UNORDERED_ACCESS: u32 = 0x80;

static OBS_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);
static RESHADE_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// Pure policy helper: returns `true` when virtual Vulkan swapchain should be enabled
/// given `PEERPARTY_VK_VIRTUAL_SWAPCHAIN` and whether a conflicting hook (OBS or ReShade)
/// is loaded.
/// Explicit `0`/`false`/`off`/`no` always disables; explicit `1`/`true`/`on`/`yes`
/// forces it on even when a conflicting hook is loaded; unset/default auto-disables when
/// one is loaded.
pub(crate) fn virtual_swapchain_allowed_val(val: Option<&str>, conflict_hook_loaded: bool) -> bool {
    if !is_virtual_swapchain_enabled_val(val) {
        return false;
    }
    !conflict_hook_loaded || val.and_then(peerparty_protocol::env::parse_bool) == Some(true)
}

/// Fast gate before checking device/descriptor eligibility.
pub(super) fn should_try() -> bool {
    if crate::sys::wine::is_wine() || !capture::wanted() || capture::pixels() {
        return false;
    }
    let val = std::env::var(peerparty_protocol::env::VK_VIRTUAL_SWAPCHAIN).ok();
    if !is_virtual_swapchain_enabled_val(val.as_deref()) {
        return false;
    }
    let obs = super::super::obs_vulkan_hook_loaded();
    let reshade = super::super::reshade_loaded();
    if !virtual_swapchain_allowed_val(val.as_deref(), obs || reshade) {
        if obs && !OBS_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
            log!(
                "video: OBS Vulkan/graphics hook detected; disabling virtual Vulkan swapchain for coexistence (set {}=1 to force)",
                peerparty_protocol::env::VK_VIRTUAL_SWAPCHAIN
            );
        }
        if reshade && !RESHADE_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
            log!(
                "video: ReShade detected; disabling virtual Vulkan swapchain for coexistence (set {}=1 to force)",
                peerparty_protocol::env::VK_VIRTUAL_SWAPCHAIN
            );
        }
        return false;
    }
    true
}

/// Returns `true` when `info` describes a standard 2D swapchain that can be backed directly
/// by a `SLOTS`-image `D3d11Ring` imported into Vulkan without losing required semantics.
pub(super) fn is_eligible_info(info: &SwapchainInfo) -> bool {
    is_virtual_swapchain_eligible(
        info.format,
        VirtualSwapchainGeometry {
            width: info.width,
            height: info.height,
            array_layers: info.layers,
            min_image_count: info.min_images,
            image_usage: info.usage,
            flags: info.flags,
            sharing_mode: info.sharing,
            queue_family_index_count: info.family_count,
            has_queue_family_indices: info.families != 0,
        },
    )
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
    proto_virtual_image_usage(vk_usage, true)
}

/// Updates `HAS_VIRTUAL_SWAPCHAIN` from `world.virtual_swaps`.
pub(super) fn sync_has_virtual_swapchain(world: &World) {
    HAS_VIRTUAL_SWAPCHAIN.store(!world.virtual_swaps.is_empty(), Ordering::Release);
}

/// Per-slot command entry on Windows: `(VkCommandBuffer, VkFence, done_VkSemaphore)`.
type WinCmdEntry = (usize, u64, u64);

struct WinCmdPoolBackend<'a> {
    dev: usize,
    fx: &'a Funcs,
}

impl CommandPoolBackend for WinCmdPoolBackend<'_> {
    type Pool = u64;
    type Entry = WinCmdEntry;

    fn create_pool(
        &mut self,
        queue_family: u32,
        slot_count: usize,
    ) -> Option<(Self::Pool, Vec<Self::Entry>)> {
        let (pool, entries, _) = command_ring(self.fx, self.dev, queue_family, slot_count, false)?;
        Some((pool, entries))
    }

    fn destroy_pool(
        &mut self,
        pool: Self::Pool,
        entries: Vec<Self::Entry>,
        pending_gpu_slots: &[usize],
    ) {
        let pending_fences: Vec<u64> = pending_gpu_slots
            .iter()
            .filter_map(|&i| entries.get(i).map(|e| e.1))
            .collect();
        if !pending_fences.is_empty() {
            unsafe {
                (self.fx.wait_fences)(
                    self.dev,
                    pending_fences.len() as u32,
                    pending_fences.as_ptr(),
                    1,
                    1_000_000_000,
                )
            };
        }
        destroy_ring(self.fx, self.dev, pool, entries);
    }
}

/// Zero-copy virtual Vulkan swapchain backed directly by `D3d11Ring` shared textures and
/// an imported `ID3D11Fence` timeline semaphore.
pub(super) struct VirtualSwapchain {
    pub(super) dev: usize,
    ring: D3d11Ring,
    /// Per-slot `VkDeviceMemory` handles matching `core.images()`.
    image_memories: Vec<u64>,
    /// Imported `D3d11Ring::content_handle()` Vulkan timeline semaphore.
    content_sem: u64,
    /// Imported `D3d11Ring::release_handle()` Vulkan timeline semaphore (optional; enables
    /// event-driven `vkWaitSemaphores` in `vkAcquireNextImageKHR`).
    release_sem: u64,
    reported_epoch: u64,
    core: VirtualSwapchainCore<usize, u64, WinCmdEntry>,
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
        let prev_gen = (info.old != 0)
            .then_some(info.old)
            .and_then(|old| world.virtual_swaps.get(&old))
            .map(|v| v.ring.generation);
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

        let params = unsafe {
            extract_virtual_image_params(
                info.flags,
                info.next as *const c_void,
                info.sharing,
                info.family_count,
                info.families as *const u32,
            )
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
                params.image_flags,
                usage,
                info.sharing,
                &params.queue_families,
                &params.view_formats,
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
            ring.report_replacing(prev_gen, "vulkan");
            reported_epoch = capture::epoch();
        }

        let (vk_images, image_memories): (Vec<u64>, Vec<u64>) = images.into_iter().unzip();
        let handle = NEXT_VIRTUAL_HANDLE.alloc();
        let vsc = VirtualSwapchain {
            dev,
            ring,
            image_memories,
            content_sem,
            release_sem,
            reported_epoch,
            core: VirtualSwapchainCore::with_extent(
                vk_images.clone(),
                SwapchainExtent::new(info.width, info.height),
                usage,
                params.is_concurrent,
            ),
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
        self.core.retire();
    }

    pub(super) fn vk_images(&self) -> Vec<u64> {
        self.core.images().to_vec()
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
        let dev = self.dev;
        self.core.reclaim_gpu_slots(|_, entry| {
            entry
                .is_some_and(|(_, fence, _)| unsafe { (fx.wait_fences)(dev, 1, &fence, 1, 0) } == 0)
        });
    }

    /// Destroys all Vulkan resources owned by this virtual swapchain (after waiting for any
    /// in-flight present submits) and drops its `D3d11Ring`.
    pub(super) fn destroy(mut self, fx: &Funcs, dev: usize) {
        let mut pool_backend = WinCmdPoolBackend { dev, fx };
        let content_sem = std::mem::take(&mut self.content_sem);
        let release_sem = std::mem::take(&mut self.release_sem);
        let mut image_memories = std::mem::take(&mut self.image_memories);
        self.core.destroy_with(&mut pool_backend, |images| {
            if content_sem != 0 {
                unsafe { (fx.destroy_semaphore)(dev, content_sem, 0) };
            }
            if release_sem != 0 {
                unsafe { (fx.destroy_semaphore)(dev, release_sem, 0) };
            }
            for (&img, mem) in images.iter().zip(image_memories.drain(..)) {
                unsafe {
                    (fx.destroy_image)(dev, img, 0);
                    (fx.free_mem)(dev, mem, 0);
                }
            }
        });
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
        let w = crate::sys::lock(&STATE.world);
        w.virtual_swaps.get(&swapchain)?.vk_images()
    };
    Some(unsafe { copy_swapchain_images(&images, p_count, p_images) })
}

struct WinSignalCtx {
    queue: Option<usize>,
    default_family: Option<u32>,
    submit_fn: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
}

struct WinWaitCtx {
    wait_info: capture::SlotWaitInfo,
    release_sem: u64,
    wait_semaphores:
        Option<unsafe extern "system" fn(usize, *const vkcapture::SemaphoreWaitInfo, u64) -> i32>,
    allow_busy_fallback: bool,
}

struct WinAcquireDriver {
    dev: usize,
    swapchain: u64,
    cap_deadline: Instant,
    reading_yields: u32,
}

impl AcquireDriver for WinAcquireDriver {
    type SignalCtx = WinSignalCtx;
    type WaitCtx = WinWaitCtx;

    fn try_acquire_step(
        &mut self,
        start: Instant,
        timeout_ns: u64,
    ) -> AcquireAttempt<Self::SignalCtx, Self::WaitCtx> {
        let mut w = crate::sys::lock(&STATE.world);
        let world = &mut *w;
        let Some(vsc) = world.virtual_swaps.get_mut(&self.swapchain) else {
            return AcquireAttempt::OutOfDate;
        };
        if vsc.core.is_retired() || capture::pixels() {
            return AcquireAttempt::OutOfDate;
        }
        let Some(d) = world.devices.get_mut(&self.dev) else {
            return AcquireAttempt::OutOfDate;
        };
        if d.funcs.is_none() {
            d.funcs = super::funcs(self.dev);
        }
        let Some(fx) = d.funcs.as_ref() else {
            return AcquireAttempt::OutOfDate;
        };
        vsc.reclaim_gpu_slots(fx);

        let live = capture::compositor_live();
        let generation = vsc.ring.generation;
        let released = vsc.ring.released();
        let allow_busy_fallback = should_allow_busy_fallback(timeout_ns, start.elapsed());
        if let Some(idx) = vsc.core.try_acquire(
            live && !allow_busy_fallback,
            |s| capture::is_slot_busy_for(generation, s, released),
            |_| false,
        ) {
            let queue = vsc.core.present_queue().or_else(|| {
                world
                    .queues
                    .iter()
                    .find(|(_, (qdev, _))| *qdev == self.dev)
                    .map(|(&q, _)| q)
            });
            AcquireAttempt::Acquired {
                slot_idx: idx,
                status: vsc.core.status().vk_result(),
                signal_ctx: WinSignalCtx {
                    queue,
                    default_family: d.default_queue_family,
                    submit_fn: fx.submit,
                },
            }
        } else {
            let wait_info = if live && !allow_busy_fallback {
                let core = &vsc.core;
                capture::slot_wait_info_for(
                    generation,
                    SLOTS,
                    |s| {
                        core.slot(s)
                            .is_some_and(|st| !st.acquired && !st.gpu_pending)
                    },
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
            AcquireAttempt::Wait(WinWaitCtx {
                wait_info,
                release_sem: vsc.release_sem,
                wait_semaphores,
                allow_busy_fallback,
            })
        }
    }

    fn wait_for_slot(&mut self, wait_ctx: Self::WaitCtx, deadline: Option<Instant>) -> bool {
        let now = Instant::now();
        if !wait_ctx.allow_busy_fallback
            && let Some(target_val) = wait_ctx.wait_info.min_release_fence
            && wait_ctx.release_sem != 0
            && let Some(wait_fn) = wait_ctx.wait_semaphores
        {
            let rem_ns = capped_wait_timeout_ns(deadline, self.cap_deadline, now);
            if rem_ns > 0 {
                self.reading_yields = 0;
                let info = vkcapture::SemaphoreWaitInfo {
                    s_type: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
                    next: 0,
                    flags: VK_SEMAPHORE_WAIT_ANY_BIT,
                    semaphore_count: 1,
                    semaphores: &wait_ctx.release_sem,
                    values: &target_val,
                };
                let res = unsafe { wait_fn(self.dev, &info, rem_ns) };
                if res == VK_SUCCESS || res == VK_TIMEOUT {
                    return true;
                }
            }
        }
        if wait_ctx.wait_info.has_reading_only && self.reading_yields < 4 {
            self.reading_yields += 1;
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
        true
    }

    fn signal_acquire_sync(&mut self, ctx: Self::SignalCtx, semaphore: u64, fence: u64) -> i32 {
        let queue = match ctx.queue {
            Some(q) if q != 0 => q,
            _ => {
                let mut q = 0usize;
                if let Some(fam) = ctx.default_family {
                    let get_q_pfn = real_for(Some(self.dev), DispatchFn::GetQueue);
                    if get_q_pfn != 0 {
                        let get_q: GetQueue = unsafe { std::mem::transmute(get_q_pfn) };
                        unsafe { get_q(self.dev, fam, 0, &mut q) };
                        if q != 0 {
                            note_queue(&mut q, self.dev, fam);
                        }
                    }
                }
                q
            }
        };
        if queue == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let submit_info = empty_signal_raw_submit_info(&semaphore);
        with_queue_submit_lock(queue, || {
            if semaphore != 0 {
                unsafe { (ctx.submit_fn)(queue, 1, &submit_info, fence) }
            } else {
                unsafe { (ctx.submit_fn)(queue, 0, std::ptr::null(), fence) }
            }
        })
    }

    fn cancel_acquired(&mut self, slot_idx: usize) {
        let mut w = crate::sys::lock(&STATE.world);
        if let Some(vsc) = w.virtual_swaps.get_mut(&self.swapchain) {
            vsc.core.cancel_acquired(slot_idx);
        }
    }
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
        let w = crate::sys::lock(&STATE.world);
        if !w.virtual_swaps.contains_key(&swapchain) {
            return None;
        }
    }
    let mut driver = WinAcquireDriver {
        dev,
        swapchain,
        cap_deadline: Instant::now() + Duration::from_millis(SLOT_WAIT_CAP_MS),
        reading_yields: 0,
    };
    Some(unsafe { drive_acquire(&mut driver, timeout, semaphore, fence, out_index) })
}

/// Pre-checks whether `swapchain`/`slot_idx` is still active and eligible for virtual
/// presentation before the overlay draws into it. When retired or pixel mode toggled on,
/// clears `acquired` so the caller can return `VK_ERROR_OUT_OF_DATE_KHR` without drawing
/// or consuming the game's wait semaphores.
pub(super) fn check_presentable(swapchain: u64, slot_idx: usize) -> bool {
    let mut w = crate::sys::lock(&STATE.world);
    let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) else {
        return false;
    };
    vsc.core.check_presentable(slot_idx, capture::pixels())
}

struct PresentPrep {
    dev: usize,
    plan: PresentSlotPlan<WinCmdEntry>,
    content_sem: u64,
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

struct WinPresentBarrierBackend<'a> {
    queue: usize,
    prep: &'a PresentPrep,
    waits: *const u64,
    need_signal_sem: bool,
    present_fence: Option<u64>,
}

impl PresentBarrierBackend for WinPresentBarrierBackend<'_> {
    type Output = ();

    fn wait_previous_gpu(&mut self) -> bool {
        let (_, fence, _) = self.prep.plan.cmd_entry;
        unsafe { (self.prep.wait_fences)(self.prep.dev, 1, &fence, 1, 1_000_000_000) == VK_SUCCESS }
    }

    fn with_submit_lock<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        with_queue_submit_lock(self.queue, || f(self))
    }

    fn reset_and_begin(&mut self) -> bool {
        let (cmd, fence, _) = self.prep.plan.cmd_entry;
        let begin = BeginInfo {
            s_type: 42,
            next: 0,
            flags: 0x1,
            inheritance: 0,
        };
        unsafe {
            (self.prep.reset_fences)(self.prep.dev, 1, &fence) == VK_SUCCESS
                && (self.prep.reset_cmd)(cmd, 0) == VK_SUCCESS
                && (self.prep.begin)(cmd, &begin) == VK_SUCCESS
        }
    }

    fn record_barrier(&mut self, rel: &PresentReleaseBarrier) {
        let (cmd, _, _) = self.prep.plan.cmd_entry;
        let bar = rel.to_raw();
        unsafe {
            (self.prep.barrier)(
                cmd,
                rel.src_stage_mask,
                rel.dst_stage_mask,
                0,
                0,
                0,
                0,
                0,
                1,
                &bar,
            );
        }
    }

    fn end_and_submit(&mut self, wait_stages: &PresentWaitStages) -> Option<Self::Output> {
        let (cmd, fence, done_sem) = self.prep.plan.cmd_entry;
        if unsafe { (self.prep.end)(cmd) } != VK_SUCCESS {
            return None;
        }
        let signals_two = [done_sem, self.prep.content_sem];
        let signal_values_two = [0u64, self.prep.ready];
        let signals_one = [self.prep.content_sem];
        let signal_values_one = [self.prep.ready];
        let (signal_count, signals_ptr, signal_values_ptr) = if self.need_signal_sem {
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
        let actual_wait_count = wait_stages.count();
        let submit = SubmitInfo {
            s_type: 4,
            next: &tl as *const vkcapture::TimelineSubmitInfo as usize,
            wait_count: actual_wait_count,
            waits: if actual_wait_count > 0 {
                self.waits
            } else {
                std::ptr::null()
            },
            stages: wait_stages.as_ptr(),
            cmd_count: 1,
            cmds: &cmd,
            signal_count,
            signals: signals_ptr,
        };
        let ok = unsafe { (self.prep.submit)(self.queue, 1, &submit, fence) } == VK_SUCCESS;
        if ok && let Some(pf) = self.present_fence {
            let _ = unsafe { (self.prep.submit)(self.queue, 0, std::ptr::null(), pf) };
        }
        ok.then_some(())
    }
}

/// Releases acquired virtual swapchain image indices (for `vkReleaseSwapchainImagesEXT` /
/// `vkReleaseSwapchainImagesKHR`). Returns `true` if `swapchain` is a virtual swapchain.
pub(super) fn release_images(swapchain: u64, indices: &[u32]) -> bool {
    let mut w = crate::sys::lock(&STATE.world);
    let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) else {
        return false;
    };
    for &idx in indices {
        vsc.core.cancel_acquired(idx as usize);
    }
    true
}

/// Returns `true` if `swapchain` is a PeerParty-owned virtual swapchain.
pub(super) fn is_virtual(swapchain: u64) -> bool {
    swapchain != 0
        && crate::sys::lock(&STATE.world)
            .virtual_swaps
            .contains_key(&swapchain)
}

/// Consumes wait semaphores (when `consume_waits`) and/or signals `present_fence` via an
/// empty `vkQueueSubmit` so a refused virtual present never leaks unsignaled
/// `VkSwapchainPresentFenceInfoEXT` fences or unconsumed wait semaphores.
pub(super) fn signal_refused_present_sync(
    queue: usize,
    consume_waits: bool,
    wait_count: u32,
    waits: *const u64,
    present_fence: Option<u64>,
) -> bool {
    let has_waits = consume_waits && wait_count > 0 && !waits.is_null();
    let fence = present_fence.unwrap_or(0);
    if !has_waits && fence == 0 {
        return false;
    }
    let submit_fn = {
        let mut w = crate::sys::lock(&STATE.world);
        let Some(&(dev, _)) = w.queues.get(&queue) else {
            return false;
        };
        let Some(d) = w.devices.get_mut(&dev) else {
            return false;
        };
        if d.funcs.is_none() {
            d.funcs = super::funcs(dev);
        }
        d.funcs.as_ref().map(|fx| fx.submit)
    };
    let Some(submit_fn) = submit_fn else {
        return false;
    };
    with_queue_submit_lock(queue, || {
        if has_waits {
            let stages =
                PresentWaitStages::new(wait_count, true, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT);
            let submit = SubmitInfo {
                s_type: 4,
                next: 0,
                wait_count: stages.count(),
                waits,
                stages: stages.as_ptr(),
                cmd_count: 0,
                cmds: std::ptr::null(),
                signal_count: 0,
                signals: std::ptr::null(),
            };
            unsafe { submit_fn(queue, 1, &submit, fence) == VK_SUCCESS }
        } else {
            unsafe {
                let _ = submit_fn(queue, 0, std::ptr::null(), fence);
            }
            false
        }
    })
}

/// Presents one virtual swapchain slot: transitions `PRESENT_SRC_KHR -> GENERAL`, releases
/// queue-family ownership to `VK_QUEUE_FAMILY_EXTERNAL`, signals the shared `ID3D11Fence`
/// timeline semaphore in a single `vkQueueSubmit`, and publishes `(generation, slot, ready)`
/// to `RingHeader`.
pub(super) fn present_slot(
    queue: usize,
    swapchain: u64,
    slot_idx: usize,
    wait_count: u32,
    waits: *const u64,
    need_signal_sem: bool,
    present_fence: Option<u64>,
) -> PresentVirtualOutcome {
    const NOT_SUBMITTED_OOD: PresentVirtualOutcome = PresentVirtualOutcome {
        result: VK_ERROR_OUT_OF_DATE_KHR,
        consumed_waits: false,
        next_semaphore: None,
    };
    let prep = {
        let mut w = crate::sys::lock(&STATE.world);
        let Some(&(dev, family)) = w.queues.get(&queue) else {
            return NOT_SUBMITTED_OOD;
        };
        let world = &mut *w;
        let Some(vsc) = world.virtual_swaps.get_mut(&swapchain) else {
            return NOT_SUBMITTED_OOD;
        };
        let pixels = capture::pixels();
        if !vsc.core.check_presentable(slot_idx, pixels) {
            return NOT_SUBMITTED_OOD;
        }
        vsc.ensure_reported();
        let Some(d) = world.devices.get_mut(&dev) else {
            vsc.core.cancel_acquired(slot_idx);
            return NOT_SUBMITTED_OOD;
        };
        if d.funcs.is_none() {
            d.funcs = super::funcs(dev);
        }
        let Some(fx) = d.funcs.as_ref() else {
            vsc.core.cancel_acquired(slot_idx);
            return NOT_SUBMITTED_OOD;
        };
        let mut pool_backend = WinCmdPoolBackend { dev, fx };
        let Some(plan) =
            vsc.core
                .prepare_present(&mut pool_backend, slot_idx, family, queue, false)
        else {
            return NOT_SUBMITTED_OOD;
        };
        let ready = vsc.ring.next_content_value();
        PresentPrep {
            dev,
            plan,
            content_sem: vsc.content_sem,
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

    let mut barrier_backend = WinPresentBarrierBackend {
        queue,
        prep: &prep,
        waits,
        need_signal_sem,
        present_fence,
    };
    let submit_ok = submit_present_release(
        &prep.plan,
        wait_count,
        !waits.is_null(),
        &mut barrier_backend,
    )
    .is_some();

    let (status, alive) = {
        let mut w = crate::sys::lock(&STATE.world);
        if let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) {
            vsc.core.complete_present(slot_idx, submit_ok, true, false);
            (vsc.core.status(), true)
        } else {
            (SwapchainStatus::OutOfDate, false)
        }
    };

    if !submit_ok {
        crate::log_throttled!(3, |n| log!(
            "video: virtual Vulkan swapchain present submit failed (call {n})"
        ));
        return NOT_SUBMITTED_OOD;
    }

    if capture::enabled() {
        capture::publish(prep.generation, slot_idx, prep.ready);
    }
    let (_, _, done_sem) = prep.plan.cmd_entry;
    PresentVirtualOutcome {
        result: status.present_result(true),
        consumed_waits: true,
        next_semaphore: (need_signal_sem && alive).then_some(done_sem),
    }
}

#[cfg(test)]
mod tests {
    use super::virtual_swapchain_allowed_val;

    #[test]
    fn obs_coexistence_disables_default_but_respects_explicit_override() {
        assert!(virtual_swapchain_allowed_val(None, false));
        assert!(!virtual_swapchain_allowed_val(None, true));
        assert!(!virtual_swapchain_allowed_val(Some(""), true));
        assert!(!virtual_swapchain_allowed_val(Some("  "), true));
        assert!(virtual_swapchain_allowed_val(Some("1"), true));
        assert!(virtual_swapchain_allowed_val(Some("true"), true));
        assert!(virtual_swapchain_allowed_val(Some("ON"), true));
        assert!(!virtual_swapchain_allowed_val(Some("0"), false));
        assert!(!virtual_swapchain_allowed_val(Some("0"), true));
        assert!(!virtual_swapchain_allowed_val(Some("false"), true));
    }
}
