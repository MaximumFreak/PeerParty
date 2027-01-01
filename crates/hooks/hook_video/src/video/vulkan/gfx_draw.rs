use super::*;

/// The swap chain's images, the first time they're needed.
pub(in crate::video::vulkan) fn ensure_images(
    fx: &Funcs,
    dev: usize,
    swap_id: u64,
    swap: &mut Swap,
) {
    if swap.images.is_empty() {
        let mut n = 0u32;
        // SAFETY: `dev` and `swap_id` are valid Vulkan handles; querying count with null output array.
        if unsafe { (fx.get_images)(dev, swap_id, &mut n, std::ptr::null_mut()) } != 0 || n == 0 {
            return;
        }
        let mut images = vec![0; n as usize];
        // SAFETY: `images` has capacity for `n` `VkImage` handles.
        if unsafe { (fx.get_images)(dev, swap_id, &mut n, images.as_mut_ptr()) } == 0 {
            images.truncate(n as usize);
            swap.targets = vec![(0, 0); images.len()];
            swap.images = images;
        }
    }
}

const INLINE_FENCES: usize = 8;

enum FenceList {
    Empty,
    Inline {
        buf: [u64; INLINE_FENCES],
        len: usize,
    },
    Heap(Vec<u64>),
}

impl FenceList {
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    fn as_slice(&self) -> &[u64] {
        match self {
            Self::Empty => &[],
            Self::Inline { buf, len } => buf.get(..*len).unwrap_or(buf.as_slice()),
            Self::Heap(v) => v.as_slice(),
        }
    }
}

struct DrawWait {
    dev: usize,
    family: u32,
    swap_id: u64,
    index: usize,
    at: usize,
    cmd: usize,
    fence: u64,
    sem: u64,
    wait_fences_fn: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32,
    all_fences: FenceList,
}

struct SubmitJob {
    dev: usize,
    family: u32,
    at: usize,
    cmd: usize,
    fence: u64,
    sem: u64,
    submit_fn: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
}

fn finish_submit(job: SubmitJob, queue: usize, info: &PresentInfo) -> Option<u64> {
    let SubmitJob {
        dev,
        family,
        at,
        cmd,
        fence,
        sem,
        submit_fn,
    } = job;
    // COLOR_ATTACHMENT_OUTPUT for each semaphore the game's present waits on: a handful,
    // so on the stack unless a game passes more.
    let (short, long);
    let stages: &[u32] = if info.wait_count <= 16 {
        short = [0x10000u32; 16];
        short.get(..info.wait_count as usize).unwrap_or(&short)
    } else {
        long = vec![0x10000u32; info.wait_count as usize];
        &long
    };
    let submit = SubmitInfo {
        s_type: 4,
        next: 0,
        wait_count: info.wait_count,
        waits: info.waits,
        stages: stages.as_ptr(),
        cmd_count: 1,
        cmds: &cmd,
        signal_count: 1,
        signals: &sem,
    };
    let submit_res = if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
        virtual_swapchain::with_queue_submit_lock(queue, || {
            // SAFETY: `queue`, `submit`, and `fence` are valid Vulkan handles; serialized by submit lock.
            unsafe { (submit_fn)(queue, 1, &submit, fence) }
        })
    } else {
        // SAFETY: `queue`, `submit`, and `fence` are valid Vulkan handles.
        unsafe { (submit_fn)(queue, 1, &submit, fence) }
    };
    if submit_res != 0 {
        recover_failed_submit(dev, family, at, fence);
        crate::log_throttled!(3, |n| log!(
            "video: the overlay's Vulkan commands couldn't be submitted (call {n}); the frame is shown without it"
        ));
        return None;
    }
    Some(sem)
}

fn record_under_world(
    world: &mut World,
    queue: usize,
    f: &crate::video::Frame,
    wait: (usize, u32, u64, usize, usize, usize, u64, u64),
    drained: bool,
) -> Option<SubmitJob> {
    let (dev, family, swap_id, index, at, cmd, fence, sem) = wait;
    let (recheck_dev, recheck_family) = *world.queues.get(&queue)?;
    if recheck_dev != dev || recheck_family != family {
        return None;
    }
    let swap = world.swaps.get_mut(&swap_id)?;
    if !swap.drawable {
        return None;
    }
    let image = *swap.images.get(index)?;
    let (sw, sh) = (swap.width, swap.height);
    let d = world.devices.get_mut(&dev)?;
    {
        let (_, ring, next) = d.pools.get(&family)?;
        if *next != at || ring.get(at).copied() != Some((cmd, fence, sem)) {
            return None;
        }
    }
    let fx = d.funcs.as_ref()?;
    let enc = encoding(swap.format, swap.color_space);
    let want_srgb = enc == Encoding::Plain && srgb(swap.format);
    if !drained
        && d.gfx
            .as_ref()
            .is_some_and(|g| g.needs_full_drain(f, at, want_srgb))
    {
        // Format/size changed while unlocked; skip this frame and drain outside the lock next frame.
        return None;
    }
    if d.gfx.is_none() {
        d.gfx = Gfx::new(fx, dev, d.phys);
    }
    let g = d.gfx.as_mut()?;
    let wait_noop = || {};
    if !g.stage(fx, dev, f, at, &wait_noop)
        || !g.ensure_frame_objects(fx, dev, f.w, f.h, &wait_noop)
    {
        return None;
    }
    g.bind_view(fx, dev, want_srgb, &wait_noop);
    let pass = g.pass(fx, dev, swap.format, PRESENT_SRC, enc)?;
    // A view and framebuffer per swap chain image, made the first time it's drawn into.
    let target = swap.targets.get_mut(index)?;
    if target.1 == 0 {
        let vi = ViewInfo {
            s_type: 15,
            next: 0,
            flags: 0,
            image,
            view_type: 1,
            format: swap.format,
            components: [0; 4],
            range: [1, 0, 1, 0, 1],
        };
        // SAFETY: `dev`, `vi`, and `&mut target.0` are valid for `vkCreateImageView`.
        let r = unsafe { (fx.gfx.create_view)(dev, &vi, 0, &mut target.0) };
        if !made(r, &mut target.0) {
            return None;
        }
        let fbi = FramebufferInfo {
            s_type: 37,
            next: 0,
            flags: 0,
            pass: pass.0,
            count: 1,
            attachments: &target.0,
            width: sw,
            height: sh,
            layers: 1,
        };
        // SAFETY: `dev`, `fbi`, and `&mut target.1` are valid for `vkCreateFramebuffer`.
        let r = unsafe { (fx.gfx.create_framebuffer)(dev, &fbi, 0, &mut target.1) };
        if !made(r, &mut target.1) {
            // SAFETY: `target.0` was just created on `dev` and is not referenced by any framebuffer.
            unsafe { (fx.gfx.destroy_view)(dev, target.0, 0) };
            target.0 = 0;
            return None;
        }
    }
    let framebuffer = target.1;
    let (_, _, next) = d.pools.get_mut(&family)?;
    *next = (at + 1) % RING;
    // SAFETY: `fence` was just waited on so `cmd` is idle and safe to reset and record.
    unsafe {
        (fx.reset_fences)(dev, 1, &fence);
        (fx.reset_cmd)(cmd, 0);
        let begin = BeginInfo {
            s_type: 42,
            next: 0,
            flags: 0x1,
            inheritance: 0,
        }; // ONE_TIME_SUBMIT
        (fx.begin)(cmd, &begin);
    }
    g.record(fx, cmd, pass, framebuffer, sw, sh);
    // SAFETY: `cmd` is in recording state.
    unsafe { (fx.end)(cmd) };
    Some(SubmitJob {
        dev,
        family,
        at,
        cmd,
        fence,
        sem,
        submit_fn: fx.submit,
    })
}

enum PrepareResult {
    Ready(Option<SubmitJob>),
    Wait(DrawWait),
}

fn collect_all_fences(d: &Dev) -> FenceList {
    let mut buf = [0u64; INLINE_FENCES];
    let mut len = 0usize;
    let mut heap: Option<Vec<u64>> = None;
    for f_handle in d.pools.values().flat_map(|p| p.1.iter().map(|r| r.1)) {
        if let Some(v) = heap.as_mut() {
            v.push(f_handle);
        } else if let Some(slot) = buf.get_mut(len) {
            *slot = f_handle;
            len += 1;
        } else {
            let mut v = Vec::with_capacity(len + 8);
            v.extend_from_slice(&buf);
            v.push(f_handle);
            heap = Some(v);
        }
    }
    if let Some(v) = heap {
        FenceList::Heap(v)
    } else if len == 0 {
        FenceList::Empty
    } else {
        FenceList::Inline { buf, len }
    }
}

fn prepare_draw_wait(
    wait_dev: usize,
    queue: usize,
    info: &PresentInfo,
    f: &crate::video::Frame,
) -> Option<PrepareResult> {
    let mut w = crate::sys::lock(&STATE.world);
    let (dev, family) = *w.queues.get(&queue)?;
    if dev != wait_dev {
        return None;
    }
    // SAFETY: `info.swap_count > 0` and `info.swaps` / `info.indices` are checked non-null.
    let swap_id = unsafe { *info.swaps };
    // SAFETY: Same preconditions as `swap_id`.
    let index = unsafe { *info.indices } as usize;
    let world = &mut *w;
    let swap = world.swaps.get_mut(&swap_id)?;
    if !swap.drawable {
        return None;
    }
    let d = world.devices.get_mut(&dev)?;
    let flags = d.family_flags(family);
    if flags != 0 && flags & 0x1 == 0 {
        // A queue that only presents: no drawing can be recorded for it.
        crate::log_throttled!(1, |_| {
            log!(
                "video: the game presents on a Vulkan queue without graphics (family {family}, flags {flags:#x}); the overlay isn't drawn into its frames"
            );
        });
        return None;
    }
    if d.funcs.is_none() {
        d.funcs = funcs(dev);
    }
    let fx = d.funcs.as_ref()?;
    ensure_images(fx, dev, swap_id, swap);
    let _image = *swap.images.get(index)?;
    // Command pool and ring for this queue family.
    if let std::collections::hash_map::Entry::Vacant(e) = d.pools.entry(family) {
        let ring = command_ring(fx, dev, family, RING, true)?;
        e.insert(ring);
    }
    let (at, cmd, fence, sem) = {
        let (_, ring, next) = d.pools.get(&family)?;
        let at = *next;
        let (cmd, fence, sem) = ring.get(at).copied()?;
        (at, cmd, fence, sem)
    };
    let enc = encoding(swap.format, swap.color_space);
    let want_srgb = enc == Encoding::Plain && srgb(swap.format);
    let need_drain = d
        .gfx
        .as_ref()
        .is_some_and(|g| g.needs_full_drain(f, at, want_srgb));
    let all_fences = if need_drain {
        collect_all_fences(d)
    } else {
        FenceList::Empty
    };
    let wait_fences_fn = fx.wait_fences;
    // Fast path: non-blocking poll while holding `fence_wait_lock` and `STATE.world`.
    // When the fence(s) are already signaled we record and release `STATE.world` once
    // instead of dropping and re-acquiring it.
    let drained = !all_fences.is_empty();
    let ready = if drained {
        let slice = all_fences.as_slice();
        // SAFETY: All handles are live `VkFence`s belonging to `dev` under `fence_wait_lock`.
        unsafe { (wait_fences_fn)(dev, slice.len() as u32, slice.as_ptr(), 1, 0) == 0 }
    } else {
        // SAFETY: `fence` is a valid `VkFence` belonging to `dev` under `fence_wait_lock`.
        unsafe { (wait_fences_fn)(dev, 1, &fence, 1, 0) == 0 }
    };
    if ready {
        return Some(PrepareResult::Ready(record_under_world(
            &mut w,
            queue,
            f,
            (dev, family, swap_id, index, at, cmd, fence, sem),
            drained,
        )));
    }
    drop(w);
    Some(PrepareResult::Wait(DrawWait {
        dev,
        family,
        swap_id,
        index,
        at,
        cmd,
        fence,
        sem,
        wait_fences_fn,
        all_fences,
    }))
}

fn recover_failed_submit(dev: usize, family: u32, at: usize, fence: u64) {
    // The fence was reset for this submit and nothing will signal it now: a signalled
    // one takes its place, or every later use of this entry would wait a second on it.
    // Acquire `fence_wait_lock` BEFORE `STATE.world` so no thread is waiting on `fence`
    // or any ring fence in `vkWaitForFences` when we destroy/replace them.
    let Some(wait_lock) = fence_wait_lock(dev) else {
        return;
    };
    let _wait_guard = crate::sys::lock(&wait_lock);
    let removed = {
        let mut w = crate::sys::lock(&STATE.world);
        if let Some(d) = w.devices.get_mut(&dev)
            && let Some(fx) = d.funcs.as_ref()
        {
            let fence_info = Flagged {
                s_type: 8,
                next: 0,
                flags: 1,
                extra: 0,
            };
            let mut fresh = 0u64;
            let replaced = if let Some((_, ring, _)) = d.pools.get_mut(&family)
                && let Some(entry) = ring.get_mut(at)
                && entry.1 == fence
            {
                // SAFETY: Submit failed so `fence` is not in flight on the GPU, and
                // `_wait_guard` excludes concurrent `vkWaitForFences` callers.
                unsafe { (fx.destroy_fence)(dev, fence, 0) };
                entry.1 = 0;
                // SAFETY: `dev`, `fence_info`, and `&mut fresh` are valid for `vkCreateFence`.
                let r = unsafe { (fx.create_fence)(dev, &fence_info, 0, &mut fresh) };
                if made(r, &mut fresh) {
                    entry.1 = fresh;
                    true
                } else {
                    false
                }
            } else {
                true
            };
            if !replaced {
                d.pools
                    .remove(&family)
                    .map(|(pool, ring, _)| (pool, ring, fx.wait_fences, fx.device_wait_idle))
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some((pool, ring, wait_fences, device_wait_idle)) = removed {
        let remaining: Vec<u64> = ring.iter().map(|r| r.1).filter(|&f| f != 0).collect();
        if !remaining.is_empty() {
            // SAFETY: All collected handles are live `VkFence`s belonging to `dev`,
            // and `_wait_guard` excludes concurrent `vkWaitForFences` callers.
            let r = unsafe {
                wait_fences(
                    dev,
                    remaining.len() as u32,
                    remaining.as_ptr(),
                    1,
                    1_000_000_000,
                )
            };
            if r != 0 {
                log!(
                    "vulkan: overlay submit-failure ring fence wait did not finish ({r}); calling vkDeviceWaitIdle"
                );
                // SAFETY: `dev` is live and `STATE.world` is not held so submissions
                // and presents cannot deadlock.
                unsafe { device_wait_idle(dev) };
            }
        }
        let w = crate::sys::lock(&STATE.world);
        if let Some(fx) = w.devices.get(&dev).and_then(|d| d.funcs.as_ref()) {
            destroy_ring(fx, dev, pool, ring);
        }
    }
}

const MAX_WAIT_SEMAPHORES: u32 = 256;

/// Draws the overlay over the image `present` is about to show. Returns the semaphore
/// the present must wait on instead of the game's, or None to present untouched.
pub(in crate::video::vulkan) fn draw(queue: usize, info: &PresentInfo) -> Option<u64> {
    let f = frame()?;
    if info.swap_count == 0
        || info.swaps.is_null()
        || info.indices.is_null()
        || (info.wait_count > 0 && info.waits.is_null())
        || info.wait_count > MAX_WAIT_SEMAPHORES
    {
        return None;
    }
    // Acquire the per-device `fence_wait_lock` BEFORE snapshotting fence handles so no
    // concurrent `submit_res != 0` path can destroy a fence while `vkWaitForFences` runs.
    let (wait_dev, wait_lock) = {
        let w = crate::sys::lock(&STATE.world);
        let (dev, _) = *w.queues.get(&queue)?;
        let lock = Arc::clone(&w.devices.get(&dev)?.fence_wait_lock);
        (dev, lock)
    };
    let wait_guard = crate::sys::lock(&wait_lock);
    // Poll the next ring slot's fence (and all fences on full drain) non-blockingly while
    // holding `STATE.world` so signaled steady-state frames merge Lock 2 and Lock 3. If not
    // yet signaled, drop `STATE.world` before waiting up to 1s so other threads aren't blocked.
    let DrawWait {
        dev,
        family,
        swap_id,
        index,
        at,
        cmd,
        fence,
        sem,
        wait_fences_fn,
        all_fences,
    } = match prepare_draw_wait(wait_dev, queue, info, &f)? {
        PrepareResult::Ready(job) => {
            drop(wait_guard);
            return finish_submit(job?, queue, info);
        }
        PrepareResult::Wait(dw) => dw,
    };
    let drained = !all_fences.is_empty();
    // SAFETY: `fence` is a valid `VkFence` belonging to `dev` and guarded by `wait_guard`.
    unsafe { (wait_fences_fn)(dev, 1, &fence, 1, 1_000_000_000) };
    if drained {
        let slice = all_fences.as_slice();
        // SAFETY: All collected handles are live `VkFence`s belonging to `dev` and guarded by `wait_guard`.
        unsafe {
            (wait_fences_fn)(dev, slice.len() as u32, slice.as_ptr(), 1, 1_000_000_000);
        }
    }
    drop(wait_guard);
    let job = {
        let mut w = crate::sys::lock(&STATE.world);
        record_under_world(
            &mut w,
            queue,
            &f,
            (dev, family, swap_id, index, at, cmd, fence, sem),
            drained,
        )
    };
    finish_submit(job?, queue, info)
}

/// A command pool on queue `family` (its buffers resettable) and `n` entries of a
/// command buffer, a fence (`signalled` or not) and a semaphore; none of it left behind
/// when something can't be made.
pub(in crate::video::vulkan) fn command_ring(
    fx: &Funcs,
    dev: usize,
    family: u32,
    n: usize,
    signalled: bool,
) -> Option<super::CommandRing> {
    let pool_info = Flagged {
        s_type: 39,
        next: 0,
        flags: 0x2,
        extra: family,
    };
    let mut pool = 0u64;
    // SAFETY: `dev`, `pool_info`, and `&mut pool` are valid for `vkCreateCommandPool`.
    let r = unsafe { (fx.create_pool)(dev, &pool_info, 0, &mut pool) };
    if !made(r, &mut pool) {
        return None;
    }
    let mut ring = Vec::with_capacity(n);
    for _ in 0..n {
        let mut cmd = 0usize;
        let ai = AllocInfo {
            s_type: 40,
            next: 0,
            pool,
            level: 0,
            count: 1,
        };
        let (mut fence, mut sem) = (0u64, 0u64);
        let fence_info = Flagged {
            s_type: 8,
            next: 0,
            flags: u32::from(signalled),
            extra: 0,
        };
        let sem_info = Flagged {
            s_type: 9,
            next: 0,
            flags: 0,
            extra: 0,
        };
        // SAFETY: `dev`, `ai`, and `&mut cmd` are valid for `vkAllocateCommandBuffers`.
        let ok = unsafe { (fx.alloc_cmd)(dev, &ai, &mut cmd) } == 0 && cmd != 0;
        // SAFETY: `dev`, `fence_info`, and `&mut fence` are valid for `vkCreateFence`.
        let fr = unsafe { (fx.create_fence)(dev, &fence_info, 0, &mut fence) };
        let ok = ok && made(fr, &mut fence);
        // SAFETY: `dev`, `sem_info`, and `&mut sem` are valid for `vkCreateSemaphore`.
        let sr = unsafe { (fx.create_semaphore)(dev, &sem_info, 0, &mut sem) };
        let ok = ok && made(sr, &mut sem);
        if !ok {
            // SAFETY: `fence` and `sem` are each either 0 (ignored by Vulkan) or newly created idle objects.
            unsafe {
                (fx.destroy_semaphore)(dev, sem, 0);
                (fx.destroy_fence)(dev, fence, 0);
            }
            destroy_ring(fx, dev, pool, ring);
            log!("video: Vulkan command buffers couldn't be made on queue family {family}");
            return None;
        }
        // A command buffer is dispatchable: it carries the device's dispatch pointer,
        // which the loader expects to find set when it's allocated outside the loader.
        // SAFETY: Both `cmd` and `dev` are valid Vulkan dispatchable handles whose first word
        // is the loader dispatch table pointer.
        unsafe { *(cmd as *mut usize) = *(dev as *const usize) };
        ring.push((cmd, fence, sem));
    }
    Some((pool, ring, 0))
}

/// A `command_ring`'s objects (none in use any more).
pub(in crate::video::vulkan) fn destroy_ring(
    fx: &Funcs,
    dev: usize,
    pool: u64,
    ring: Vec<(usize, u64, u64)>,
) {
    // SAFETY: Caller guarantees none of the ring's fences, semaphores, or command pool are in use.
    unsafe {
        for (_, fence, sem) in ring {
            (fx.destroy_fence)(dev, fence, 0);
            (fx.destroy_semaphore)(dev, sem, 0);
        }
        // Its command buffers go with it.
        (fx.destroy_pool)(dev, pool, 0);
    }
}
