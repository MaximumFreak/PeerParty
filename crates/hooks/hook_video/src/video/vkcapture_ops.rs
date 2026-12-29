//! Vulkan external image/fence import and frame capture/readback submission helpers.

use std::ffi::CStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::vk_ffi::raw::BufferBarrier;

use super::{
    BeginInfo, D3D11_TEXTURE, D3D12_FENCE, Dedicated, Done, ExternalImage, Funcs, IGNORED,
    ImageInfo, Import, ImportSemaphoreWin32, Job, MemAlloc, More, Pfn, PfnCmdCopyImage,
    PfnCmdCopyImageToBuffer, PfnGetMemoryWin32HandleProperties, PfnImportSemaphoreWin32Handle,
    PfnInvalidateMappedMemoryRanges, PfnWaitSemaphores, PresentInfo, SEMAPHORE_TYPE_TIMELINE,
    STATE, SemaphoreTypeInfo, SubmitInfo, TRANSFER_DST, TRANSFER_SRC, TimelineSubmitInfo,
    Win32Props, dxgi_color_space, made, pixel_format,
};
use crate::log;
use crate::video::capture::{self, Kind};

pub(super) struct SharedImageDesc {
    pub handle: usize,
    pub w: u32,
    pub h: u32,
    pub format: u32,
}

pub(in crate::video) struct ImportImageDesc<'a> {
    pub handle: usize,
    pub w: u32,
    pub h: u32,
    pub format: u32,
    pub flags: u32,
    pub usage: u32,
    pub sharing: u32,
    pub queue_families: &'a [u32],
    pub view_formats: &'a [u32],
}

/// An image of `w x h` in `format` on the memory of the Direct3D 11 texture `handle`.
pub(super) fn import(
    fx: &Funcs,
    more: &More,
    dev: usize,
    phys: usize,
    desc: SharedImageDesc,
) -> Option<(u64, u64)> {
    import_image(
        fx,
        more,
        dev,
        phys,
        ImportImageDesc {
            handle: desc.handle,
            w: desc.w,
            h: desc.h,
            format: desc.format,
            flags: 0,
            usage: 0x1 | 0x2,
            sharing: 0,
            queue_families: &[],
            view_formats: &[],
        },
    )
}

/// Imports a shared Direct3D 11 texture NT `handle` into `dev` as a `VkImage` with the
/// requested `flags`, `format`, `usage`, `sharing` mode, concurrent `queue_families`, and
/// optional `view_formats` (`VkImageFormatListCreateInfo`).
pub(in crate::video) fn import_image(
    fx: &Funcs,
    more: &More,
    dev: usize,
    phys: usize,
    desc: ImportImageDesc<'_>,
) -> Option<(u64, u64)> {
    let ImportImageDesc {
        handle,
        w,
        h,
        format,
        flags,
        usage,
        sharing,
        queue_families,
        view_formats,
    } = desc;
    let format_list = (!view_formats.is_empty()).then_some(super::super::ImageFormatListInfo {
        s_type: super::super::VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
        next: 0,
        view_format_count: view_formats.len() as u32,
        view_formats: view_formats.as_ptr(),
    });
    let external = ExternalImage {
        s_type: 1000072001,
        next: format_list.as_ref().map_or(0, |f| {
            f as *const super::super::ImageFormatListInfo as usize
        }),
        handle_types: D3D11_TEXTURE,
    };
    let (family_count, families) = if sharing == 1 && !queue_families.is_empty() {
        (
            queue_families.len() as u32,
            queue_families.as_ptr() as usize,
        )
    } else {
        (0, 0)
    };
    let ii = ImageInfo {
        s_type: 14,
        next: &external as *const ExternalImage as usize,
        flags,
        image_type: 1,
        format,
        extent: [w, h, 1],
        mips: 1,
        layers: 1,
        samples: 1,
        tiling: 0,
        usage,
        sharing,
        family_count,
        families,
        initial_layout: 0,
    };
    let mut image = 0u64;
    // SAFETY: `dev`, `ii`, and `image` are valid for `vkCreateImage`.
    let rc = unsafe { (fx.create_image)(dev, &ii, 0, &mut image) };
    if !made(rc, &mut image) {
        return None;
    }
    let mut reqs = [0u64; 3];
    // SAFETY: `image` is a live `VkImage` on `dev`.
    unsafe { (fx.image_reqs)(dev, image, &mut reqs) };
    let mut props = Win32Props {
        s_type: 1000073002,
        next: 0,
        bits: 0,
    };
    let Some(win32_props) = more.win32_props else {
        // SAFETY: Destroying the unbacked image we created above.
        unsafe { (fx.destroy_image)(dev, image, 0) };
        return None;
    };
    // SAFETY: `handle` is a valid NT handle for a shared D3D11 texture and `props` is writable.
    let bits =
        if unsafe { win32_props(dev, D3D11_TEXTURE, handle, &mut props) } == 0 && props.bits != 0 {
            reqs[2] & u64::from(props.bits)
        } else {
            reqs[2]
        };
    let Some(type_index) = super::super::device_local_memory_type(fx, phys, bits) else {
        // SAFETY: Destroying the unbacked image we created above.
        unsafe { (fx.destroy_image)(dev, image, 0) };
        return None;
    };
    let dedicated = Dedicated {
        s_type: 1000127001,
        next: 0,
        image,
        buffer: 0,
    };
    let import = Import {
        s_type: 1000073000,
        next: &dedicated as *const Dedicated as usize,
        handle_type: D3D11_TEXTURE,
        handle,
        name: 0,
    };
    let ma = MemAlloc {
        s_type: 5,
        next: &import as *const Import as usize,
        size: reqs[0],
        type_index,
    };
    let mut mem = 0u64;
    // SAFETY: `ma` chains valid dedicated/win32-import structs outliving this call.
    if unsafe { (fx.alloc_mem)(dev, &ma, 0, &mut mem) } != 0 {
        // SAFETY: Destroying the unbacked image we created above.
        unsafe { (fx.destroy_image)(dev, image, 0) };
        return None;
    }
    // SAFETY: `image` and `mem` are live handles on `dev` with compatible requirements.
    if unsafe { (fx.bind_image)(dev, image, mem, 0) } != 0 {
        // SAFETY: Cleaning up the image and memory created in this function.
        unsafe {
            (fx.destroy_image)(dev, image, 0);
            (fx.free_mem)(dev, mem, 0);
        }
        return None;
    }
    Some((image, mem))
}

/// Imports `D3d11Ring`'s shared `ID3D11Fence` NT handle as a Vulkan timeline semaphore.
pub(in crate::video) fn import_fence(
    fx: &Funcs,
    more: &More,
    dev: usize,
    handle: usize,
) -> Option<u64> {
    let import_sem = more.import_sem_win32?;
    let sem_type = SemaphoreTypeInfo {
        s_type: 1000207002,
        next: 0,
        semaphore_type: SEMAPHORE_TYPE_TIMELINE,
        initial_value: 0,
    };
    let sci = super::super::Flagged {
        s_type: 9,
        next: &sem_type as *const SemaphoreTypeInfo as usize,
        flags: 0,
        extra: 0,
    };
    let mut sem = 0u64;
    // SAFETY: `dev`, `sci`, `sem_type`, and `sem` are valid for `vkCreateSemaphore`.
    let rc = unsafe { (fx.create_semaphore)(dev, &sci, 0, &mut sem) };
    if !made(rc, &mut sem) {
        return None;
    }
    let info = ImportSemaphoreWin32 {
        s_type: 1000078000,
        next: 0,
        semaphore: sem,
        flags: 0,
        handle_type: D3D12_FENCE,
        handle,
        name: 0,
    };
    // SAFETY: `sem` is a newly created timeline semaphore and `handle` is a shared D3D11 fence NT handle.
    if unsafe { import_sem(dev, &info) } != 0 {
        // SAFETY: Import failed; destroying the unused semaphore we created.
        unsafe { (fx.destroy_semaphore)(dev, sem, 0) };
        return None;
    }
    Some(sem)
}

pub(in crate::video) fn more(get: impl Fn(&CStr) -> Pfn) -> Option<More> {
    let (c, b, p, s, inv) = (
        get(c"vkCmdCopyImage"),
        get(c"vkCmdCopyImageToBuffer"),
        get(c"vkGetMemoryWin32HandlePropertiesKHR"),
        get(c"vkImportSemaphoreWin32HandleKHR"),
        get(c"vkInvalidateMappedMemoryRanges"),
    );
    let wait_sem = {
        let core = get(c"vkWaitSemaphores");
        if core != 0 {
            core
        } else {
            get(c"vkWaitSemaphoresKHR")
        }
    };
    // SAFETY: Vulkan device proc pointers returned by `vkGetDeviceProcAddr` match their C signatures.
    (c != 0 && b != 0).then(|| unsafe {
        More {
            copy_image: std::mem::transmute::<Pfn, PfnCmdCopyImage>(c),
            copy_to_buffer: std::mem::transmute::<Pfn, PfnCmdCopyImageToBuffer>(b),
            win32_props: (p != 0)
                .then(|| std::mem::transmute::<Pfn, PfnGetMemoryWin32HandleProperties>(p)),
            import_sem_win32: (s != 0)
                .then(|| std::mem::transmute::<Pfn, PfnImportSemaphoreWin32Handle>(s)),
            wait_semaphores: (wait_sem != 0)
                .then(|| std::mem::transmute::<Pfn, PfnWaitSemaphores>(wait_sem)),
            invalidate_mem: (inv != 0)
                .then(|| std::mem::transmute::<Pfn, PfnInvalidateMappedMemoryRanges>(inv)),
        }
    })
}

/// Copies the image `info` presents into a free slot, after `wait` (the overlay's
/// semaphore) or the game's semaphores. Returns the semaphore the present must wait on
/// instead, or None when this frame isn't copied.
pub(in crate::video) fn capture(
    queue: usize,
    info: &PresentInfo,
    wait: Option<u64>,
) -> Option<u64> {
    if info.swap_count == 0 || info.swaps.is_null() || info.indices.is_null() || !capture::enabled()
    {
        return None;
    }
    if capture::pixels() {
        return read_back(queue, info, wait);
    }
    // Pre-create the private D3D11 device outside `STATE.world` only when `ensure` needs one;
    // on the steady-state `None` path, keep the lock and resolved handles into `capture_locked_with`.
    let mut w = crate::sys::lock(&STATE.world);
    let (dev, family) = *w.queues.get(&queue)?;
    // SAFETY: `info.swap_count > 0` and `info.swaps` / `info.indices` are checked non-null.
    let swap_id = unsafe { *info.swaps };
    // SAFETY: Same preconditions as `swap_id`.
    let index = unsafe { *info.indices } as usize;
    let world = &mut *w;
    let swap = world.swaps.get_mut(&swap_id)?;
    if !swap.capturable {
        return None;
    }
    let target = super::SwapchainTarget {
        swap: swap_id,
        w: swap.width,
        h: swap.height,
        format: swap.format,
        color_space: swap.color_space,
    };
    let d = world.devices.get_mut(&dev)?;
    if !copies_on(d, family) {
        return None;
    }
    let need_luid = {
        let c = d.capture.as_ref()?;
        if !c.can_import {
            return None;
        }
        c.needs_private(&target)
    };
    let mut created_private = None;
    let Some(luid) = need_luid else {
        let prepared = capture_locked_with(
            &mut created_private,
            CaptureTarget {
                dev,
                family,
                swap_id,
                index,
                swap,
                d,
            },
        );
        drop(w);
        let out = prepared.and_then(|(entry, submit_fn, outcome, busy)| {
            submit_copy(queue, info, wait, submit_fn, entry, outcome, busy)
        });
        drop(created_private);
        return out;
    };
    drop(w);
    let (pd, pctx) = super::private_device(luid)?;
    // SAFETY: `private_device` transfers newly created owned COM pointers.
    created_private = Some(unsafe {
        (
            peerparty_base::com::ComPtr::from_raw(pd)?,
            peerparty_base::com::ComPtr::from_raw(pctx)?,
        )
    });
    let out = capture_locked(queue, info, wait, &mut created_private);
    drop(created_private);
    out
}

struct CaptureTarget<'a> {
    dev: usize,
    family: u32,
    swap_id: u64,
    index: usize,
    swap: &'a mut super::super::Swap,
    d: &'a mut super::super::Dev,
}

type PrivateDevicePair = Option<(
    peerparty_base::com::ComPtr<peerparty_base::com::d3d11::ID3D11Device>,
    peerparty_base::com::ComPtr<peerparty_base::com::d3d11::ID3D11DeviceContext>,
)>;

#[derive(Clone, Copy)]
struct SubmitEntry {
    dev: usize,
    e: usize,
    cmd: usize,
    fence: u64,
    sem: u64,
}

type SubmitFn = unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32;

enum SubmitOutcome {
    Timeline {
        generation: u32,
        slot: usize,
        ready: u64,
        content_sem: u64,
    },
    Publish {
        generation: u32,
        slot: usize,
        in_flight: Arc<[AtomicU32; SLOTS]>,
    },
    Readback(Done),
}

fn prepare_entry(
    c: &mut super::VkCapture,
    dev: usize,
    e: usize,
    with_busy: bool,
) -> Option<(SubmitEntry, Option<Arc<AtomicBool>>)> {
    let en = c.entries.get(e)?;
    let busy = with_busy.then(|| {
        en.busy.store(true, Ordering::Release);
        en.busy.clone()
    });
    let id = SubmitEntry {
        dev,
        e,
        cmd: en.cmd,
        fence: en.fence,
        sem: en.sem,
    };
    Some((id, busy))
}

fn capture_locked(
    queue: usize,
    info: &PresentInfo,
    wait: Option<u64>,
    created_private: &mut PrivateDevicePair,
) -> Option<u64> {
    let (entry, submit_fn, outcome, busy) = {
        let mut w = crate::sys::lock(&STATE.world);
        let (dev, family) = *w.queues.get(&queue)?;
        // SAFETY: `info.swap_count > 0` and `info.swaps` / `info.indices` are checked non-null.
        let swap_id = unsafe { *info.swaps };
        // SAFETY: Same preconditions as `swap_id`.
        let index = unsafe { *info.indices } as usize;
        let world = &mut *w;
        let swap = world.swaps.get_mut(&swap_id)?;
        if !swap.capturable {
            return None;
        }
        let d = world.devices.get_mut(&dev)?;
        if !copies_on(d, family) {
            return None;
        }
        capture_locked_with(
            created_private,
            CaptureTarget {
                dev,
                family,
                swap_id,
                index,
                swap,
                d,
            },
        )
    }?;
    submit_copy(queue, info, wait, submit_fn, entry, outcome, busy)
}

fn capture_locked_with(
    created_private: &mut PrivateDevicePair,
    target: CaptureTarget<'_>,
) -> Option<(
    SubmitEntry,
    SubmitFn,
    SubmitOutcome,
    Option<Arc<AtomicBool>>,
)> {
    let CaptureTarget {
        dev,
        family,
        swap_id,
        index,
        swap,
        d,
    } = target;
    if d.funcs.is_none() {
        d.funcs = super::super::funcs(dev);
    }
    let fx = d.funcs.as_ref()?;
    super::super::gfx::ensure_images(fx, dev, swap_id, swap);
    let image = *swap.images.get(index)?;
    let (sw, sh, format, space) = (swap.width, swap.height, swap.format, swap.color_space);
    let phys = d.phys;
    let c = d.capture.as_mut()?;
    if !c.can_import {
        return None;
    }
    // `created_private` is owned by `capture`, so any raced duplicate drops after `w`.
    *created_private = created_private
        .take()
        .and_then(|pair| c.install_private(pair));
    if c.more.is_none() {
        let gdpa = super::super::HOOKS.detours.get_device_proc.get()?;
        c.more = more(|n| {
            // SAFETY: `dev` is a live `VkDevice` and `n` is a NUL-terminated Vulkan proc name.
            unsafe { gdpa.call(dev, n.as_ptr()) }
        });
    }
    if !c.ensure(
        fx,
        dev,
        phys,
        super::SwapchainTarget {
            swap: swap_id,
            w: sw,
            h: sh,
            format,
            color_space: space,
        },
    ) || !c.ensure_pool(fx, dev, family)
    {
        return None;
    }
    let content_sem = c.content_sem;
    if content_sem.is_some() {
        c.reclaim_gpu(fx, dev);
    } else if !c.ensure_worker(fx, dev) {
        return None;
    }
    let ring = c.ring.as_ref()?;
    let generation = ring.generation;
    let slot = if content_sem.is_some() {
        ring.pick()?
    } else {
        ring.pick_except(|s| {
            c.in_flight
                .get(s)
                .is_some_and(|a| a.load(Ordering::Acquire) == generation)
        })?
    };
    let e =
        peerparty_vk_proto::vk_swapchain::pick_round_robin_slot(c.entries.len(), c.next, |i| {
            c.entries
                .get(i)
                .is_some_and(|en| !en.gpu_pending && !en.busy.load(Ordering::Acquire))
        })?;
    c.next = (e + 1) % c.entries.len();
    let (cmd, fence) = c.entries.get(e).map(|en| (en.cmd, en.fence))?;
    let dst = c.images.get(slot)?.0;
    let more = c.more.as_ref()?;
    let (before, after) =
        peerparty_vk_proto::vk_swapchain::CaptureCopyBarriers::new(image, dst, family, true, false)
            .to_raw();
    let region = peerparty_vk_proto::vk_swapchain::full_image_copy_2d(sw, sh);
    // SAFETY: `cmd` is idle (reclaimed above) and `image`, `dst`, `fence`, barriers, and `region` are valid.
    unsafe {
        (fx.reset_fences)(dev, 1, &fence);
        (fx.reset_cmd)(cmd, 0);
        let begin = BeginInfo {
            s_type: 42,
            next: 0,
            flags: 0x1,
            inheritance: 0,
        };
        (fx.begin)(cmd, &begin);
        (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 2, before.as_ptr());
        (more.copy_image)(cmd, image, TRANSFER_SRC, dst, TRANSFER_DST, 1, &region);
        (fx.barrier)(cmd, 0x1000, 0x2000, 0, 0, 0, 0, 0, 2, after.as_ptr());
        (fx.end)(cmd);
    }
    let submit_fn = fx.submit;
    // Reserve the entry before releasing `STATE.world`; non-timeline uses `busy` so
    // `reclaim_gpu` cannot reuse `cmd`/`fence` before the worker job is queued.
    let (entry, busy) = prepare_entry(c, dev, e, content_sem.is_none())?;
    let outcome = if let Some(content_sem) = content_sem {
        let ready = c.ring.as_mut()?.next_content_value();
        if let Some(en) = c.entries.get_mut(e) {
            en.gpu_pending = true;
        }
        SubmitOutcome::Timeline {
            generation,
            slot,
            ready,
            content_sem,
        }
    } else {
        if let Some(a) = c.in_flight.get(slot) {
            a.store(generation, Ordering::Release);
        }
        SubmitOutcome::Publish {
            generation,
            slot,
            in_flight: c.in_flight.clone(),
        }
    };
    Some((entry, submit_fn, outcome, busy))
}

fn submit_copy(
    queue: usize,
    info: &PresentInfo,
    wait: Option<u64>,
    submit_fn: SubmitFn,
    id: SubmitEntry,
    outcome: SubmitOutcome,
    busy: Option<Arc<AtomicBool>>,
) -> Option<u64> {
    let (wait_count, waits) = match wait.as_ref() {
        Some(s) => (1, s as *const u64),
        None => (info.wait_count, info.waits),
    };
    let wait_stages = peerparty_vk_proto::vk_swapchain::PresentWaitStages::new(
        wait_count,
        !waits.is_null(),
        peerparty_vk_proto::vk_ffi::VK_PIPELINE_STAGE_TRANSFER_BIT,
    );
    let wait_count = wait_stages.count();
    let waits = if wait_count > 0 {
        waits
    } else {
        std::ptr::null()
    };
    let (signals, signal_values, tl);
    let submit = if let SubmitOutcome::Timeline {
        ready, content_sem, ..
    } = &outcome
    {
        signals = [id.sem, *content_sem];
        signal_values = [0u64, *ready];
        tl = TimelineSubmitInfo {
            s_type: 1000207003,
            next: 0,
            wait_count: 0,
            wait_values: std::ptr::null(),
            signal_count: 2,
            signal_values: signal_values.as_ptr(),
        };
        SubmitInfo {
            s_type: 4,
            next: &tl as *const TimelineSubmitInfo as usize,
            wait_count,
            waits,
            stages: wait_stages.as_ptr(),
            cmd_count: 1,
            cmds: &id.cmd,
            signal_count: 2,
            signals: signals.as_ptr(),
        }
    } else {
        SubmitInfo {
            s_type: 4,
            next: 0,
            wait_count,
            waits,
            stages: wait_stages.as_ptr(),
            cmd_count: 1,
            cmds: &id.cmd,
            signal_count: 1,
            signals: &id.sem,
        }
    };
    let submit_res = submit_on_queue(submit_fn, queue, &submit, id.fence);
    if submit_res != 0 {
        if let SubmitOutcome::Publish {
            slot, in_flight, ..
        } = &outcome
            && let Some(a) = in_flight.get(*slot)
        {
            a.store(0, Ordering::Release);
        }
        if let Some(busy) = busy {
            busy.store(false, Ordering::Release);
        } else {
            let mut w = crate::sys::lock(&STATE.world);
            if let Some(c) = w.devices.get_mut(&id.dev).and_then(|d| d.capture.as_mut())
                && let Some(entry) = c.entries.get_mut(id.e)
                && (entry.cmd, entry.fence, entry.sem) == (id.cmd, id.fence, id.sem)
            {
                entry.gpu_pending = false;
            }
        }
        if !matches!(outcome, SubmitOutcome::Readback(_)) {
            crate::log_throttled!(3, |n| log!(
                "video: a Vulkan frame's copy couldn't be submitted (call {n}); the session keeps the one before"
            ));
        }
        return None;
    }
    if let SubmitOutcome::Timeline {
        generation,
        slot,
        ready,
        ..
    } = outcome
    {
        capture::publish(generation, slot, ready);
        return Some(id.sem);
    }
    let mut w = crate::sys::lock(&STATE.world);
    let in_flight_ref = if let SubmitOutcome::Publish {
        slot, in_flight, ..
    } = &outcome
    {
        Some((*slot, Arc::clone(in_flight)))
    } else {
        None
    };
    if let Some(c) = w.devices.get_mut(&id.dev).and_then(|d| d.capture.as_mut())
        && let Some(entry) = c.entries.get_mut(id.e)
        && (entry.cmd, entry.fence, entry.sem) == (id.cmd, id.fence, id.sem)
    {
        let busy = entry.busy.clone();
        let done = match outcome {
            SubmitOutcome::Publish {
                generation, slot, ..
            } => Done::Publish {
                generation,
                slot,
                in_flight: c.in_flight.clone(),
            },
            SubmitOutcome::Readback(done) => done,
            SubmitOutcome::Timeline { .. } => unreachable!(),
        };
        if c.tx.as_ref().is_none_or(|tx| {
            tx.send(Job {
                fence: id.fence,
                done,
                busy,
            })
            .is_err()
        }) {
            // The command buffer was already submitted to the GPU: mark it `gpu_pending` so
            // `reclaim_gpu` / `idle` wait for its fence before resetting or destroying it.
            if let Some(en) = c.entries.get_mut(id.e) {
                en.busy.store(false, Ordering::Release);
                en.gpu_pending = true;
            }
            if let Some((slot, _)) = in_flight_ref
                && let Some(a) = c.in_flight.get(slot)
            {
                a.store(0, Ordering::Release);
            }
        }
    } else {
        if let Some(busy) = busy {
            busy.store(false, Ordering::Release);
        }
        if let Some((slot, in_flight)) = in_flight_ref
            && let Some(a) = in_flight.get(slot)
        {
            a.store(0, Ordering::Release);
        }
    }
    Some(id.sem)
}

/// Submits a real-swapchain capture command buffer on `queue`, serializing with the
/// per-queue submit lock whenever a virtual swapchain is also active on the device so
/// `vkAcquireNextImageKHR`'s empty sync submit never races on the same `VkQueue`.
fn submit_on_queue(
    submit_fn: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
    queue: usize,
    submit: &SubmitInfo,
    fence: u64,
) -> i32 {
    if super::super::virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
        super::super::virtual_swapchain::with_queue_submit_lock(queue, || {
            // SAFETY: Caller ensures `queue`, `submit`, and `fence` are valid Vulkan handles/structs.
            unsafe { submit_fn(queue, 1, submit, fence) }
        })
    } else {
        // SAFETY: Same preconditions as above.
        unsafe { submit_fn(queue, 1, submit, fence) }
    }
}

/// Whether frames presented on queue `family` of `d` can be copied: not on a queue that
/// can only present (no graphics, compute or transfer), which takes no copy.
fn copies_on(d: &mut super::super::Dev, family: u32) -> bool {
    let flags = d.family_flags(family);
    if flags != 0 && flags & 0x7 == 0 {
        crate::log_throttled!(1, |_| {
            log!(
                "video: the game presents on a Vulkan queue that can't copy (family {family}, flags {flags:#x}); its frames aren't copied for the session"
            );
        });
        return false;
    }
    true
}

/// Drops any CPU readback buffers on `queue`'s device once zero-copy DMA-BUF is active,
/// waiting on pending fences/workers and freeing buffers outside `STATE.world`.
fn bypass_readback_for_dmabuf(queue: usize) {
    let pending = (|| {
        let mut w = crate::sys::lock(&STATE.world);
        let dev = w.queues.get(&queue).map(|&(dev, _)| dev)?;
        let d = w.devices.get_mut(&dev)?;
        let fx = d
            .funcs
            .as_ref()
            .map(|f| (f.wait_fences, f.destroy_buffer, f.free_mem));
        let c = d.capture.as_mut()?;
        if !c.dmabuf_bypass {
            c.dmabuf_bypass = true;
            log!("video: zero-copy DMA-BUF active; skipping CPU pixel readback");
        }
        let (wait_fences, destroy_buffer, free_mem) = fx.filter(|_| c.readback.is_some())?;
        let (fences, busy) = c.pending_for_idle();
        Some((dev, wait_fences, destroy_buffer, free_mem, fences, busy))
    })();
    let Some((dev, wait_fences, destroy_buffer, free_mem, fences, busy)) = pending else {
        return;
    };
    let start = std::time::Instant::now();
    let mut done_fences = Vec::new();
    let mut all_idle = true;
    for fence in fences {
        let rem_ns = 1_000_000_000u64.saturating_sub(start.elapsed().as_nanos() as u64);
        // SAFETY: `dev` and `fence` were snapshotted from live state before releasing `STATE.world`.
        let r = unsafe { wait_fences(dev, 1, &fence, 1, rem_ns) };
        if r <= 0 {
            done_fences.push(fence);
        } else {
            all_idle = false;
            break;
        }
    }
    if all_idle {
        while busy.iter().any(|b| b.load(Ordering::Acquire)) {
            if start.elapsed().as_millis() >= 1000 {
                all_idle = false;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    let buffers = {
        let mut w = crate::sys::lock(&STATE.world);
        if let Some(c) = w.devices.get_mut(&dev).and_then(|d| d.capture.as_mut()) {
            c.mark_idle_completed(&done_fences);
            let still_idle = all_idle
                && c.entries
                    .iter()
                    .all(|e| !e.gpu_pending && !e.busy.load(Ordering::Acquire));
            if still_idle {
                c.readback.take().map(|r| r.buffers)
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some(buffers) = buffers {
        for (buf, mem, _, _) in buffers {
            // SAFETY: All pending fences and worker jobs completed; freeing readback buffers outside `STATE.world`.
            unsafe {
                destroy_buffer(dev, buf, 0);
                free_mem(dev, mem, 0);
            }
        }
    }
}

/// Pixel mode: copies the image `info` presents into a host-visible buffer, after `wait`
/// or the game's semaphores; the thread hands it over once finished. The semaphore the
/// present must wait on instead, or None when this frame isn't copied.
fn read_back(queue: usize, info: &PresentInfo, wait: Option<u64>) -> Option<u64> {
    if info.swap_count == 0 || info.swaps.is_null() || info.indices.is_null() {
        return None;
    }
    if capture::dmabuf_active() {
        bypass_readback_for_dmabuf(queue);
        return None;
    }
    let (entry, done, busy, submit_fn) = {
        let mut w = crate::sys::lock(&STATE.world);
        let (dev, family) = *w.queues.get(&queue)?;
        // SAFETY: `info.swap_count > 0` and `info.swaps` / `info.indices` are checked non-null.
        let swap_id = unsafe { *info.swaps };
        // SAFETY: Same preconditions as `swap_id`.
        let index = unsafe { *info.indices } as usize;
        let world = &mut *w;
        let swap = world.swaps.get_mut(&swap_id)?;
        if !swap.capturable {
            return None;
        }
        let d = world.devices.get_mut(&dev)?;
        if !copies_on(d, family) {
            return None;
        }
        if d.funcs.is_none() {
            d.funcs = super::super::funcs(dev);
        }
        let fx = d.funcs.as_ref()?;
        super::super::gfx::ensure_images(fx, dev, swap_id, swap);
        let image = *swap.images.get(index)?;
        let (sw, sh, format, space) = (swap.width, swap.height, swap.format, swap.color_space);
        let phys = d.phys;
        let c = d.capture.as_mut()?;
        if c.dmabuf_bypass {
            c.dmabuf_bypass = false;
            log!("video: zero-copy DMA-BUF inactive; resuming CPU pixel readback");
        }
        if c.more.is_none() {
            let gdpa = super::super::HOOKS.detours.get_device_proc.get()?;
            c.more = more(|n| {
                // SAFETY: `dev` is a live `VkDevice` and `n` is a NUL-terminated Vulkan proc name.
                unsafe { gdpa.call(dev, n.as_ptr()) }
            });
        }
        let Some((dxgi, bpp)) = pixel_format(format) else {
            crate::log_throttled!(1, |_| log!(
                "video: Vulkan frames in format {format} can't be read back for the session"
            ));
            return None;
        };
        let kind = Kind {
            width: sw,
            height: sh,
            format: dxgi,
            color_space: dxgi_color_space(space),
        };
        if !c.ensure_readback(fx, dev, phys, kind, bpp)
            || !c.ensure_pool(fx, dev, family)
            || !c.ensure_worker(fx, dev)
        {
            return None;
        }
        c.reclaim_gpu(fx, dev);
        let r = c.readback.as_mut()?;
        let epoch = capture::epoch();
        // Keep the PixelFile cached by epoch so present checks `has_free_slot` lock-free and
        // never blocks on the worker thread's multi-MB memcpy.
        let file_target = if capture::pixels() {
            if !r.cached_file.as_ref().is_some_and(|(e, _)| *e == epoch) {
                r.cached_file = crate::sys::lock(&r.frames)
                    .prepare_file(kind)
                    .map(|f| (epoch, f));
            }
            let (_, file) = r.cached_file.as_ref()?;
            if !capture::has_free_slot(file.generation, u64::MAX, u64::MAX) {
                return None;
            }
            Some(Arc::clone(file))
        } else {
            r.cached_file = None;
            if !crate::sys::lock(&r.frames).wants(kind) {
                return None;
            }
            None
        };
        let e = peerparty_vk_proto::vk_swapchain::pick_round_robin_slot(
            c.entries.len(),
            c.next,
            |i| {
                c.entries
                    .get(i)
                    .is_some_and(|en| !en.gpu_pending && !en.busy.load(Ordering::Acquire))
            },
        )?;
        c.next = (e + 1) % c.entries.len();
        let (cmd, fence) = c.entries.get(e).map(|en| (en.cmd, en.fence))?;
        let (buffer, mem, bits, coherent) = r.buffers.get(e).copied()?;
        let more = c.more.as_ref()?;
        let (before_bar, after_bar) =
            peerparty_vk_proto::vk_swapchain::ReadbackCopyBarriers::new(image).to_raw();
        let buf_bar = BufferBarrier {
            s_type: 44,
            next: 0,
            src_access: 0x1000, // TRANSFER_WRITE
            dst_access: 0x2000, // HOST_READ
            src_family: IGNORED,
            dst_family: IGNORED,
            buffer,
            offset: 0,
            size: u64::MAX,
        };
        let region = super::super::BufferImageCopy::color_2d(0, 0, 0, sw, sh);
        // SAFETY: `cmd` is idle and `image`, `buffer`, `fence`, barriers, and `region` are valid.
        unsafe {
            (fx.reset_fences)(dev, 1, &fence);
            (fx.reset_cmd)(cmd, 0);
            let begin = BeginInfo {
                s_type: 42,
                next: 0,
                flags: 0x1,
                inheritance: 0,
            };
            (fx.begin)(cmd, &begin);
            (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &before_bar);
            (more.copy_to_buffer)(cmd, image, TRANSFER_SRC, buffer, 1, &region);
            // Make transfer writes visible to host reads (required for HOST_CACHED) and restore image layout.
            (fx.barrier)(
                cmd,
                0x1000,
                0x2000 | 0x4000,
                0,
                0,
                0,
                1,
                &buf_bar as *const BufferBarrier as usize,
                1,
                &after_bar,
            );
            (fx.end)(cmd);
        }
        let done = match file_target {
            Some(file) => Done::DeliverFile {
                bits: bits as usize,
                stride: r.stride,
                mem,
                coherent,
                file,
            },
            None => Done::Deliver {
                bits: bits as usize,
                kind,
                stride: r.stride,
                mem,
                coherent,
                frames: r.frames.clone(),
            },
        };
        // Reserve via `busy` so `reclaim_gpu` cannot reuse `cmd`/`fence` before worker enqueue.
        let (entry, busy) = prepare_entry(c, dev, e, true)?;
        (entry, done, busy, fx.submit)
    };
    submit_copy(
        queue,
        info,
        wait,
        submit_fn,
        entry,
        SubmitOutcome::Readback(done),
        busy,
    )
}
