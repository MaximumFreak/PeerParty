//! Vulkan loader/export detours and hooked entry points.

use super::*;

pub(super) type Pfn = usize;
pub(super) type GetProc = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
pub(super) type CreateDevice =
    unsafe extern "system" fn(usize, *const u8, usize, *mut usize) -> i32;
pub(super) type GetQueue = unsafe extern "system" fn(usize, u32, u32, *mut usize);
pub(super) type GetQueue2 = unsafe extern "system" fn(usize, *const QueueInfo2, *mut usize);
pub(super) type CreateSwapchain =
    unsafe extern "system" fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32;
pub(super) type GetSwapchainImages =
    unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
pub(super) type AcquireNextImage =
    unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32;
pub(super) type AcquireNextImage2 =
    unsafe extern "system" fn(usize, *const AcquireNextImageInfo, *mut u32) -> i32;
pub(super) type QueuePresent = unsafe extern "system" fn(usize, *const PresentInfo) -> i32;
pub(super) type QueueSubmit = unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32;
pub(super) type QueueSubmit2 = unsafe extern "system" fn(usize, u32, usize, u64) -> i32;
pub(super) type DestroySwapchain = unsafe extern "system" fn(usize, u64, usize);
pub(super) type DestroyDevice = unsafe extern "system" fn(usize, usize);
pub(super) type CreateSurface =
    unsafe extern "system" fn(usize, *const SurfaceInfo, usize, *mut u64) -> i32;
pub(super) type GetMemProps2 =
    unsafe extern "system" fn(usize, *mut super::super::vram::VkMemoryProperties2);

pub(super) static GET_DEVICE_PROC: OnceLock<GenericDetour<GetProc>> = OnceLock::new();
pub(super) static GET_INSTANCE_PROC: OnceLock<GenericDetour<GetProc>> = OnceLock::new();

/// The real functions behind PeerParty's versions.
#[derive(Clone, Copy, Default)]
pub(super) struct Real {
    pub(super) create_device: Pfn,
    pub(super) get_queue: Pfn,
    pub(super) get_queue2: Pfn,
    pub(super) create_swapchain: Pfn,
    pub(super) destroy_swapchain: Pfn,
    pub(super) get_swapchain_images: Pfn,
    pub(super) acquire_next_image: Pfn,
    pub(super) acquire_next_image2: Pfn,
    pub(super) present: Pfn,
    pub(super) queue_submit: Pfn,
    pub(super) queue_submit2: Pfn,
    pub(super) queue_submit2_khr: Pfn,
    pub(super) destroy_device: Pfn,
    pub(super) create_surface: Pfn,
    pub(super) get_mem_props2: Pfn,
    pub(super) get_mem_props2_khr: Pfn,
}

/// The last ones the game was given by either lookup. `vkGetInstanceProcAddr`'s are the
/// loader's, which work for every device; `vkGetDeviceProcAddr`'s are one device's driver
/// functions, which must only be called for that device (`DEV_REAL`).
pub(super) static REAL: RwLock<Real> = RwLock::new(Real {
    create_device: 0,
    get_queue: 0,
    get_queue2: 0,
    create_swapchain: 0,
    destroy_swapchain: 0,
    get_swapchain_images: 0,
    acquire_next_image: 0,
    acquire_next_image2: 0,
    present: 0,
    queue_submit: 0,
    queue_submit2: 0,
    queue_submit2_khr: 0,
    destroy_device: 0,
    create_surface: 0,
    get_mem_props2: 0,
    get_mem_props2_khr: 0,
});

/// Per device: the real functions `vkGetDeviceProcAddr` gave for it.
pub(super) static DEV_REAL: LazyLock<RwLock<HashMap<usize, Real>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Read-heavy `VkQueue -> VkDevice` lookup mirror so hot-path `vkQueueSubmit*` and
/// `vkQueuePresentKHR` calls never contend on `WORLD`.
pub(super) static QUEUE_DEVS: LazyLock<RwLock<HashMap<usize, usize>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

#[inline]
pub(super) fn device_for_queue(queue: usize) -> Option<usize> {
    QUEUE_DEVS.read().get(&queue).copied()
}

/// The real `which` for `dev`: its own driver's when the game looked it up on that device,
/// else the last one handed out.
pub(super) fn real_for(dev: Option<usize>, which: fn(&Real) -> Pfn) -> Pfn {
    if let Some(d) = dev
        && let Some(r) = DEV_REAL.read().get(&d)
        && which(r) != 0
    {
        return which(r);
    }
    which(&REAL.read())
}

/// The surfaces made, and their windows (the most recent last, a few kept).
pub(super) static SURFACES: Mutex<Vec<(u64, usize)>> = Mutex::new("video.vk.surfaces", Vec::new());
pub(super) const MAX_SURFACES: usize = 32;
/// The swap chains alive and their windows (0 when not known), and how many have one.
pub(super) static WINDOWS: Mutex<Vec<(u64, usize)>> = Mutex::new("video.vk.windows", Vec::new());
pub(super) static WINDOWED: AtomicUsize = AtomicUsize::new(0);

pub(super) type ExportDetour<T> = OnceLock<GenericDetour<T>>;
pub(super) static X_CREATE_DEVICE: ExportDetour<CreateDevice> = OnceLock::new();
pub(super) static X_GET_QUEUE: ExportDetour<GetQueue> = OnceLock::new();
pub(super) static X_GET_QUEUE2: ExportDetour<GetQueue2> = OnceLock::new();
pub(super) static X_CREATE_SWAPCHAIN: ExportDetour<CreateSwapchain> = OnceLock::new();
pub(super) static X_DESTROY_SWAPCHAIN: ExportDetour<DestroySwapchain> = OnceLock::new();
pub(super) static X_GET_SWAPCHAIN_IMAGES: ExportDetour<GetSwapchainImages> = OnceLock::new();
pub(super) static X_ACQUIRE_NEXT_IMAGE: ExportDetour<AcquireNextImage> = OnceLock::new();
pub(super) static X_ACQUIRE_NEXT_IMAGE2: ExportDetour<AcquireNextImage2> = OnceLock::new();
pub(super) static X_PRESENT: ExportDetour<QueuePresent> = OnceLock::new();
pub(super) static X_QUEUE_SUBMIT: ExportDetour<QueueSubmit> = OnceLock::new();
pub(super) static X_QUEUE_SUBMIT2: ExportDetour<QueueSubmit2> = OnceLock::new();
pub(super) static X_DESTROY_DEVICE: ExportDetour<DestroyDevice> = OnceLock::new();
pub(super) static X_CREATE_SURFACE: ExportDetour<CreateSurface> = OnceLock::new();
pub(super) static X_GET_MEM_PROPS2: ExportDetour<GetMemProps2> = OnceLock::new();
/// The loader exports patched (`patch_exports`): a lookup that hands one out isn't
/// wrapped again.
pub(super) static PATCHED: Mutex<Vec<Pfn>> = Mutex::new("video.vk.patched", Vec::new());

pub(super) fn patch<T>(slot: &OnceLock<GenericDetour<T>>, addr: Option<usize>, detour: T) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let Some(addr) = addr else { return 0 };
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    let Ok(h) = (unsafe { GenericDetour::new(target, detour) }) else {
        return 0;
    };
    if slot.set(h).is_err() {
        return 0; // patched already
    }
    if crate::sys::hook::frozen(addr, || unsafe { slot.get().unwrap().enable() }).is_ok() {
        crate::sys::lock(&PATCHED).push(addr);
        1
    } else {
        0
    }
}

/// The loader's own exports, for a game that calls them directly.
pub(super) fn patch_exports(m: windows_sys::Win32::Foundation::HMODULE) {
    // Resolve every export before taking HOOK_LOCK: GetProcAddress acquires the loader
    // lock (under Wine especially), while module-load callbacks take HOOK_LOCK under it.
    let create_device = com::proc(m, c"vkCreateDevice");
    let get_queue = com::proc(m, c"vkGetDeviceQueue");
    let get_queue2 = com::proc(m, c"vkGetDeviceQueue2");
    let create_swapchain = com::proc(m, c"vkCreateSwapchainKHR");
    let destroy_swapchain = com::proc(m, c"vkDestroySwapchainKHR");
    let get_swapchain_images = com::proc(m, c"vkGetSwapchainImagesKHR");
    let acquire_next_image = com::proc(m, c"vkAcquireNextImageKHR");
    let acquire_next_image2 = com::proc(m, c"vkAcquireNextImage2KHR");
    let present = com::proc(m, c"vkQueuePresentKHR");
    let queue_submit = com::proc(m, c"vkQueueSubmit");
    let queue_submit2 = com::proc(m, c"vkQueueSubmit2");
    let destroy_device = com::proc(m, c"vkDestroyDevice");
    let n = with_lock(|| {
        patch(
            &X_CREATE_DEVICE,
            create_device,
            create_device_export as CreateDevice,
        ) + patch(&X_GET_QUEUE, get_queue, get_queue_export as GetQueue)
            + patch(&X_GET_QUEUE2, get_queue2, get_queue2_export as GetQueue2)
            + patch(
                &X_CREATE_SWAPCHAIN,
                create_swapchain,
                create_swapchain_export as CreateSwapchain,
            )
            + patch(
                &X_DESTROY_SWAPCHAIN,
                destroy_swapchain,
                destroy_swapchain_export as DestroySwapchain,
            )
            + patch(
                &X_GET_SWAPCHAIN_IMAGES,
                get_swapchain_images,
                get_swapchain_images_export as GetSwapchainImages,
            )
            + patch(
                &X_ACQUIRE_NEXT_IMAGE,
                acquire_next_image,
                acquire_next_image_export as AcquireNextImage,
            )
            + patch(
                &X_ACQUIRE_NEXT_IMAGE2,
                acquire_next_image2,
                acquire_next_image2_export as AcquireNextImage2,
            )
            + patch(&X_PRESENT, present, queue_present_export as QueuePresent)
            + patch(
                &X_QUEUE_SUBMIT,
                queue_submit,
                queue_submit_export as QueueSubmit,
            )
            + patch(
                &X_QUEUE_SUBMIT2,
                queue_submit2,
                queue_submit2_export as QueueSubmit2,
            )
            + patch(
                &X_DESTROY_DEVICE,
                destroy_device,
                destroy_device_export as DestroyDevice,
            )
    });
    log!(
        "present: {n} of Vulkan's exports patched too (the session's window draws this copy's frames)"
    );
}

/// Our version of `name`, after noting the real one: for every device, or (a
/// `vkGetDeviceProcAddr` lookup) for `dev`'s.
pub(super) fn ours(name: &str, real: Pfn, dev: Option<usize>) -> Option<Pfn> {
    if real == 0 || crate::sys::lock(&PATCHED).contains(&real) {
        return None;
    }
    type Set = fn(&mut Real, Pfn);
    let (set, mine): (Set, Pfn) = match name {
        "vkCreateDevice" => (
            |r, p| r.create_device = p,
            create_device as *const () as usize,
        ),
        "vkGetDeviceQueue" => (|r, p| r.get_queue = p, get_queue as *const () as usize),
        "vkGetDeviceQueue2" => (|r, p| r.get_queue2 = p, get_queue2 as *const () as usize),
        "vkCreateSwapchainKHR" => (
            |r, p| r.create_swapchain = p,
            create_swapchain as *const () as usize,
        ),
        "vkDestroySwapchainKHR" => (
            |r, p| r.destroy_swapchain = p,
            destroy_swapchain as *const () as usize,
        ),
        "vkGetSwapchainImagesKHR" => (
            |r, p| r.get_swapchain_images = p,
            get_swapchain_images as *const () as usize,
        ),
        "vkAcquireNextImageKHR" => (
            |r, p| r.acquire_next_image = p,
            acquire_next_image as *const () as usize,
        ),
        "vkAcquireNextImage2KHR" => (
            |r, p| r.acquire_next_image2 = p,
            acquire_next_image2 as *const () as usize,
        ),
        "vkQueuePresentKHR" => (|r, p| r.present = p, queue_present as *const () as usize),
        "vkQueueSubmit" => (
            |r, p| r.queue_submit = p,
            queue_submit as *const () as usize,
        ),
        "vkQueueSubmit2" => (
            |r, p| r.queue_submit2 = p,
            queue_submit2 as *const () as usize,
        ),
        "vkQueueSubmit2KHR" => (
            |r, p| r.queue_submit2_khr = p,
            queue_submit2_khr as *const () as usize,
        ),
        "vkDestroyDevice" => (
            |r, p| r.destroy_device = p,
            destroy_device as *const () as usize,
        ),
        "vkCreateWin32SurfaceKHR" => (
            |r, p| r.create_surface = p,
            create_surface as *const () as usize,
        ),
        "vkGetPhysicalDeviceMemoryProperties2" if super::super::vram::share().is_some() => (
            |r, p| r.get_mem_props2 = p,
            get_mem_props2 as *const () as usize,
        ),
        "vkGetPhysicalDeviceMemoryProperties2KHR" if super::super::vram::share().is_some() => (
            |r, p| r.get_mem_props2_khr = p,
            get_mem_props2_khr as *const () as usize,
        ),
        _ => return None,
    };
    set(&mut REAL.write(), real);
    if let Some(d) = dev {
        set(DEV_REAL.write().entry(d).or_default(), real);
    }
    Some(mine)
}

pub(super) fn name_of<'a>(name: *const c_char) -> &'a str {
    if name.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("")
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_device_proc(dev: usize, name: *const c_char) -> Pfn {
        let real = unsafe { GET_DEVICE_PROC.get().unwrap().call(dev, name) };
        std::panic::catch_unwind(|| ours(name_of(name), real, Some(dev))).ok().flatten().unwrap_or(real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_instance_proc(inst: usize, name: *const c_char) -> Pfn {
        let real = unsafe { GET_INSTANCE_PROC.get().unwrap().call(inst, name) };
        std::panic::catch_unwind(|| ours(name_of(name), real, None)).ok().flatten().unwrap_or(real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_surface(inst: usize, info: *const SurfaceInfo, alloc: usize, out: *mut u64) -> i32 {
        let real: CreateSurface = unsafe { std::mem::transmute(real_for(None, |r| r.create_surface)) };
        let r = unsafe { real(inst, info, alloc, out) };
        note_surface(r, info, out);
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_surface_export(inst: usize, info: *const SurfaceInfo, alloc: usize, out: *mut u64) -> i32 {
        let r = unsafe { X_CREATE_SURFACE.get().unwrap().call(inst, info, alloc, out) };
        note_surface(r, info, out);
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_mem_props2(phys: usize, props: *mut super::super::vram::VkMemoryProperties2) {
        let real: GetMemProps2 = unsafe { std::mem::transmute(real_for(None, |r| r.get_mem_props2)) };
        unsafe { real(phys, props) };
        let _ = std::panic::catch_unwind(|| super::super::vram::clamp_vulkan_budget(props));
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_mem_props2_khr(phys: usize, props: *mut super::super::vram::VkMemoryProperties2) {
        let real: GetMemProps2 = unsafe { std::mem::transmute(real_for(None, |r| r.get_mem_props2_khr)) };
        unsafe { real(phys, props) };
        let _ = std::panic::catch_unwind(|| super::super::vram::clamp_vulkan_budget(props));
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_mem_props2_export(phys: usize, props: *mut super::super::vram::VkMemoryProperties2) {
        unsafe { X_GET_MEM_PROPS2.get().unwrap().call(phys, props) };
        let _ = std::panic::catch_unwind(|| super::super::vram::clamp_vulkan_budget(props));
    }
}

pub(super) fn note_surface(r: i32, info: *const SurfaceInfo, out: *mut u64) {
    if r != 0 || info.is_null() || out.is_null() {
        return;
    }
    let (surface, hwnd) = unsafe { (*out, (*info).hwnd) };
    let mut s = crate::sys::lock(&SURFACES);
    s.retain(|e| e.0 != surface);
    if s.len() >= MAX_SURFACES {
        s.remove(0);
    }
    s.push((surface, hwnd));
}

pub(super) fn surface_window(surface: u64) -> usize {
    crate::sys::lock(&SURFACES)
        .iter()
        .rev()
        .find(|e| e.0 == surface)
        .map_or(0, |e| e.1)
}

/// Whether a swap chain alive presents to `hwnd` (a translation layer's, when the game
/// draws with another API).
pub fn presents_to(hwnd: usize) -> bool {
    hwnd != 0 && crate::sys::lock(&WINDOWS).iter().any(|w| w.1 == hwnd)
}

/// Whether Vulkan presents at all: a swap chain alive on a known window, or a present in
/// the last second.
pub fn presents_anywhere() -> bool {
    WINDOWED.load(Ordering::Acquire) > 0 || presented_recently()
}

pub(super) fn note_window(swap: u64, hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    let mut w = crate::sys::lock(&WINDOWS);
    w.retain(|e| e.0 != swap);
    if !w.iter().any(|e| e.1 == hwnd) {
        crate::log_throttled!(4, |n| {
            log!(
                "video: a Vulkan swap chain presents to window 0x{hwnd:x}: drawn into and copied with Vulkan; the API above it, if any, leaves its frames alone (window {n})"
            )
        });
    }
    w.push((swap, hwnd));
    WINDOWED.store(w.len(), Ordering::Release);
}

pub(super) fn forget_window(swaps: &[u64]) {
    let mut w = crate::sys::lock(&WINDOWS);
    w.retain(|e| !swaps.contains(&e.0));
    WINDOWED.store(w.len(), Ordering::Release);
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_device(phys: usize, info: *const u8, alloc: usize, out: *mut usize) -> i32 {
        let real: CreateDevice = unsafe { std::mem::transmute(real_for(None, |r| r.create_device)) };
        creating_device(&|p, i, a, o| unsafe { real(p, i, a, o) }, phys, info, alloc, out)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_device_export(phys: usize, info: *const u8, alloc: usize, out: *mut usize) -> i32 {
        creating_device(&|p, i, a, o| unsafe { X_CREATE_DEVICE.get().unwrap().call(p, i, a, o) }, phys, info, alloc, out)
    }
}

/// Extracts the first `flags == 0` queue family with `queueCount > 0` from
/// `VkDeviceCreateInfo::pQueueCreateInfos`, so `vkGetDeviceQueue(dev, fam, 0, ..)` is
/// guaranteed valid even if the game calls `vkAcquireNextImageKHR` before `vkGetDeviceQueue`.
pub(super) fn default_queue_family_from_create_info(info: *const u8) -> Option<u32> {
    if info.is_null() {
        return None;
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct QueueCreateInfo {
        s_type: u32,
        next: usize,
        flags: u32,
        family: u32,
        count: u32,
        priorities: usize,
    }
    let given = unsafe { *(info as *const vkcapture::DeviceCreateInfo) };
    if given.queues == 0 || given.queue_count == 0 {
        return None;
    }
    let ptr = given.queues as *const QueueCreateInfo;
    let n = (given.queue_count as usize).min(64);
    for i in 0..n {
        let q = unsafe { *ptr.add(i) };
        if q.flags == 0 && q.count > 0 {
            return Some(q.family);
        }
    }
    None
}

/// Makes the device, with what importing shared textures (and, when supported, signalling
/// the shared content fence via timeline semaphore) takes added for a split-screen copy
/// whose frames the session draws (falling back to memory-import-only or as the game asked).
pub(super) fn creating_device(
    real: &dyn Fn(usize, *const u8, usize, *mut usize) -> i32,
    phys: usize,
    info: *const u8,
    alloc: usize,
    out: *mut usize,
) -> i32 {
    let default_queue_family = default_queue_family_from_create_info(info);
    let mut can_capture = false;
    let mut can_timeline = false;
    let mut r = None;
    if super::super::capture::wanted() && !info.is_null() {
        let given = unsafe { *(info as *const vkcapture::DeviceCreateInfo) };
        let plan = vkcapture::extensions_for(phys, &given);
        if plan.can_import {
            let need_timeline_feature =
                plan.can_timeline && !vkcapture::has_timeline_feature_struct(given.next);
            if plan.list.is_some() || need_timeline_feature {
                let mut tl = vkcapture::TimelineSemaphoreFeatures {
                    s_type: 1000207000,
                    next: given.next,
                    timeline_semaphore: 1,
                };
                let (ext_count, exts) = match plan.list.as_ref() {
                    Some(list) => (list.len() as u32, list.as_ptr()),
                    None => (given.ext_count, given.exts),
                };
                let changed = vkcapture::DeviceCreateInfo {
                    next: if need_timeline_feature {
                        &mut tl as *mut _ as usize
                    } else {
                        given.next
                    },
                    ext_count,
                    exts,
                    ..given
                };
                let hr = real(
                    phys,
                    &changed as *const vkcapture::DeviceCreateInfo as *const u8,
                    alloc,
                    out,
                );
                if hr == 0 {
                    can_capture = true;
                    can_timeline = plan.can_timeline;
                    r = Some(hr);
                } else if plan.can_timeline {
                    // Retry with shared-texture import extensions only (without timeline/win32 semaphore).
                    if let Some(mem_list) = plan.mem_only {
                        let changed_mem = vkcapture::DeviceCreateInfo {
                            ext_count: mem_list.len() as u32,
                            exts: mem_list.as_ptr(),
                            ..given
                        };
                        let hr2 = real(
                            phys,
                            &changed_mem as *const vkcapture::DeviceCreateInfo as *const u8,
                            alloc,
                            out,
                        );
                        if hr2 == 0 {
                            can_capture = true;
                            r = Some(hr2);
                        } else {
                            log!(
                                "video: the Vulkan device refused the extensions for shared textures ({hr2}); made as the game asked"
                            );
                        }
                    } else {
                        // Memory-import extensions were already requested by the game.
                        can_capture = true;
                    }
                } else {
                    log!(
                        "video: the Vulkan device refused the extensions for shared textures ({hr}); made as the game asked"
                    );
                }
            } else {
                can_capture = true;
                can_timeline = plan.can_timeline;
            }
        }
    }
    let r = r.unwrap_or_else(|| real(phys, info, alloc, out));
    if r == 0 && !out.is_null() {
        let d = unsafe { *out };
        // Without importing, its frames can still be read back (pixel mode).
        let capture = super::super::capture::wanted()
            .then(|| vkcapture::VkCapture::new(vkcapture::luid(phys), can_capture, can_timeline));
        let mut dev_state = Dev::new(phys, capture);
        dev_state.default_queue_family = default_queue_family;
        crate::sys::lock(&WORLD).devices.insert(d, dev_state);
    }
    r
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue(dev: usize, family: u32, index: u32, out: *mut usize) {
        let real: GetQueue = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.get_queue)) };
        unsafe { real(dev, family, index, out) };
        note_queue(out, dev, family);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue_export(dev: usize, family: u32, index: u32, out: *mut usize) {
        unsafe { X_GET_QUEUE.get().unwrap().call(dev, family, index, out) };
        note_queue(out, dev, family);
    }
}

pub(super) fn note_queue(out: *mut usize, dev: usize, family: u32) {
    if !out.is_null() {
        let q = unsafe { *out };
        if q != 0 {
            crate::sys::lock(&WORLD).queues.insert(q, (dev, family));
            QUEUE_DEVS.write().insert(q, dev);
            virtual_swapchain::ensure_queue_submit_lock(q);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue2(dev: usize, info: *const QueueInfo2, out: *mut usize) {
        let real: GetQueue2 = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.get_queue2)) };
        unsafe { real(dev, info, out) };
        if !info.is_null() {
            note_queue(out, dev, unsafe { (*info).family });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue2_export(dev: usize, info: *const QueueInfo2, out: *mut usize) {
        unsafe { X_GET_QUEUE2.get().unwrap().call(dev, info, out) };
        if !info.is_null() {
            note_queue(out, dev, unsafe { (*info).family });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_swapchain(dev: usize, info: *const SwapchainInfo, alloc: usize, out: *mut u64) -> i32 {
        let real: CreateSwapchain = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.create_swapchain)) };
        creating_swapchain(&|d, i, a, o| unsafe { real(d, i, a, o) }, dev, info, alloc, out)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_swapchain_export(dev: usize, info: *const SwapchainInfo, alloc: usize, out: *mut u64) -> i32 {
        creating_swapchain(&|d, i, a, o| unsafe { X_CREATE_SWAPCHAIN.get().unwrap().call(d, i, a, o) }, dev, info, alloc, out)
    }
}

/// The image usages `surface` supports for swap chains of `dev` (None when not known).
pub(super) fn surface_usage(dev: usize, surface: u64) -> Option<u32> {
    let phys = crate::sys::lock(&WORLD).devices.get(&dev)?.phys;
    type Caps = unsafe extern "system" fn(usize, u64, *mut [u32; 13]) -> i32;
    let caps: Caps = unsafe {
        std::mem::transmute(com::proc(
            module(),
            c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
        )?)
    };
    let mut c = [0u32; 13];
    // VkSurfaceCapabilitiesKHR: supportedUsageFlags is its last field.
    (unsafe { caps(phys, surface, &mut c) } == 0).then_some(c[12])
}

/// Picks a non-blocking present mode (`MAILBOX` preferred, then `IMMEDIATE`) when the
/// compositor is pacing the copy on Windows, or in Linux pixel mode whenever PeerParty's
/// frame pacer (`pace_active`) is actively capping this copy, eliminating double-VSync stutter.
pub(super) fn preferred_present_mode(dev: usize, surface: u64, given_mode: u32) -> u32 {
    if given_mode != 2
        || !super::super::capture::wanted()
        || (super::super::capture::pixels() && !super::super::capture::pace_active())
    {
        return given_mode;
    }
    let Some(phys) = crate::sys::lock(&WORLD).devices.get(&dev).map(|d| d.phys) else {
        return given_mode;
    };
    type GetModes = unsafe extern "system" fn(usize, u64, *mut u32, *mut u32) -> i32;
    let Some(f) = com::proc(module(), c"vkGetPhysicalDeviceSurfacePresentModesKHR") else {
        return given_mode;
    };
    let get_modes: GetModes = unsafe { std::mem::transmute(f) };
    let mut n = 0u32;
    if unsafe { get_modes(phys, surface, &mut n, std::ptr::null_mut()) } != 0 || n == 0 {
        return given_mode;
    }
    let mut modes = [0u32; 8];
    let cap = (n as usize).min(modes.len());
    let mut count = cap as u32;
    if unsafe { get_modes(phys, surface, &mut count, modes.as_mut_ptr()) } < 0 {
        return given_mode;
    }
    let list = &modes[..(count as usize).min(cap)];
    // MAILBOX (1) never blocks and never tears; IMMEDIATE (0) is the fallback.
    if list.contains(&1) {
        1
    } else if list.contains(&0) {
        0
    } else {
        given_mode
    }
}

/// Makes the swap chain with COLOR_ATTACHMENT (the overlay draws into its images) and,
/// for a copy whose frames the session draws, TRANSFER_SRC, as far as the surface
/// supports them. Tried once when the surface says what it supports, or when the game
/// hands an old swap chain over (a failed try retires it, and a retired one can't be
/// handed over again); else with less if the surface refuses, down to what the game
/// asked.
pub(super) fn creating_swapchain(
    real: &dyn Fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32,
    dev: usize,
    info: *const SwapchainInfo,
    alloc: usize,
    out: *mut u64,
) -> i32 {
    if info.is_null() {
        return real(dev, info, alloc, out);
    }
    let given = unsafe { *info };
    // Retire any virtual oldSwapchain up front; if we fall back to a real WSI swapchain,
    // clear `old` so the Vulkan driver never receives our synthetic handle.
    let old_was_virtual =
        if given.old != 0 && virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
            let mut w = crate::sys::lock(&WORLD);
            if let Some(old_vsc) = w.virtual_swaps.get_mut(&given.old) {
                old_vsc.retire();
                true
            } else {
                false
            }
        } else {
            false
        };

    if !out.is_null() && virtual_swapchain::should_try() {
        let created = std::panic::catch_unwind(|| {
            let mut w = crate::sys::lock(&WORLD);
            virtual_swapchain::VirtualSwapchain::try_create(&mut w, dev, &given)
        })
        .ok()
        .flatten();
        if let Some((handle, images)) = created {
            let _ = std::panic::catch_unwind(|| {
                let hwnd = surface_window(given.surface);
                super::super::report_viewport(given.width, given.height, hwnd, "vulkan");
                let mut s = Swap::new(
                    dev,
                    &SwapchainInfo {
                        usage: virtual_swapchain::virtual_image_usage(given.usage),
                        ..given
                    },
                );
                s.targets = vec![(0, 0); images.len()];
                s.images = images;
                s.capturable = true;
                crate::sys::lock(&WORLD).swaps.insert(handle, s);
                note_window(handle, hwnd);
            });
            unsafe { *out = handle };
            return VK_SUCCESS;
        }
    }

    let fallback_given = if old_was_virtual {
        SwapchainInfo { old: 0, ..given }
    } else {
        given
    };
    let mode = std::panic::catch_unwind(|| {
        preferred_present_mode(dev, fallback_given.surface, fallback_given.mode)
    })
    .unwrap_or(fallback_given.mode);
    let wanted = if super::super::capture::wanted() {
        0x10 | 0x1
    } else {
        0x10
    }; // COLOR_ATTACHMENT, TRANSFER_SRC
    let tries = match std::panic::catch_unwind(|| surface_usage(dev, fallback_given.surface))
        .ok()
        .flatten()
    {
        Some(supported) => vec![fallback_given.usage | wanted & supported],
        // Every surface supports COLOR_ATTACHMENT.
        None if fallback_given.old != 0 => vec![fallback_given.usage | 0x10],
        None if wanted != 0x10 => vec![
            fallback_given.usage | wanted,
            fallback_given.usage | 0x10,
            fallback_given.usage,
        ],
        None => vec![fallback_given.usage | 0x10, fallback_given.usage],
    };
    let mut r = 0;
    for usage in tries {
        let copy = SwapchainInfo {
            usage,
            mode,
            ..fallback_given
        };
        r = real(dev, &copy, alloc, out);
        if r == 0 {
            if !out.is_null() {
                let _ = std::panic::catch_unwind(|| note_swapchain(dev, unsafe { *out }, &copy));
            }
            return 0;
        }
        if fallback_given.old != 0 {
            log!(
                "video: the Vulkan swap chain couldn't be made with usage {usage:#x} ({r}); not tried again, its old one is retired"
            );
            return r;
        }
    }
    r
}

pub(super) fn note_swapchain(dev: usize, swap: u64, info: &SwapchainInfo) {
    let hwnd = surface_window(info.surface);
    super::super::report_viewport(info.width, info.height, hwnd, "vulkan");
    let s = Swap::new(dev, info);
    if !s.drawable || super::super::capture::wanted() && !s.capturable {
        log!(
            "video: a Vulkan swap chain made without {} (usage {:#x}): {}",
            if s.drawable {
                "TRANSFER_SRC"
            } else {
                "COLOR_ATTACHMENT"
            },
            info.usage,
            if s.drawable {
                "its frames aren't copied for the session"
            } else {
                "the overlay isn't drawn into it"
            }
        );
    }
    crate::sys::lock(&WORLD).swaps.insert(swap, s);
    note_window(swap, hwnd);
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_swapchain(dev: usize, swap: u64, alloc: usize) {
        let was_virtual = std::panic::catch_unwind(|| forget_swapchain(dev, swap)).unwrap_or(false);
        if was_virtual {
            return;
        }
        let real: DestroySwapchain = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.destroy_swapchain)) };
        unsafe { real(dev, swap, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_swapchain_export(dev: usize, swap: u64, alloc: usize) {
        let was_virtual = std::panic::catch_unwind(|| forget_swapchain(dev, swap)).unwrap_or(false);
        if was_virtual {
            return;
        }
        unsafe { X_DESTROY_SWAPCHAIN.get().unwrap().call(dev, swap, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_images(dev: usize, swap: u64, count: *mut u32, images: *mut u64) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::get_images(swap, count, images) }) {
            return r;
        }
        let real: GetSwapchainImages = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.get_swapchain_images)) };
        unsafe { real(dev, swap, count, images) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_images_export(dev: usize, swap: u64, count: *mut u32, images: *mut u64) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::get_images(swap, count, images) }) {
            return r;
        }
        unsafe { X_GET_SWAPCHAIN_IMAGES.get().unwrap().call(dev, swap, count, images) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image(dev: usize, swap: u64, timeout: u64, semaphore: u64, fence: u64, index: *mut u32) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, swap, timeout, semaphore, fence, index) }) {
            return r;
        }
        let real: AcquireNextImage = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.acquire_next_image)) };
        unsafe { real(dev, swap, timeout, semaphore, fence, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image_export(dev: usize, swap: u64, timeout: u64, semaphore: u64, fence: u64, index: *mut u32) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, swap, timeout, semaphore, fence, index) }) {
            return r;
        }
        unsafe { X_ACQUIRE_NEXT_IMAGE.get().unwrap().call(dev, swap, timeout, semaphore, fence, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image2(dev: usize, info: *const AcquireNextImageInfo, index: *mut u32) -> i32 {
        if !info.is_null() {
            let i = unsafe { *info };
            if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, i.swapchain, i.timeout, i.semaphore, i.fence, index) }) {
                return r;
            }
        }
        let real: AcquireNextImage2 = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.acquire_next_image2)) };
        unsafe { real(dev, info, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image2_export(dev: usize, info: *const AcquireNextImageInfo, index: *mut u32) -> i32 {
        if !info.is_null() {
            let i = unsafe { *info };
            if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, i.swapchain, i.timeout, i.semaphore, i.fence, index) }) {
                return r;
            }
        }
        unsafe { X_ACQUIRE_NEXT_IMAGE2.get().unwrap().call(dev, info, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit(queue: usize, count: u32, submits: *const SubmitInfo, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let real: QueueSubmit = unsafe { std::mem::transmute(real_for(dev, |r| r.queue_submit)) };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, || unsafe { real(queue, count, submits, fence) });
        }
        unsafe { real(queue, count, submits, fence) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit_export(queue: usize, count: u32, submits: *const SubmitInfo, fence: u64) -> i32 {
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, || unsafe { X_QUEUE_SUBMIT.get().unwrap().call(queue, count, submits, fence) });
        }
        unsafe { X_QUEUE_SUBMIT.get().unwrap().call(queue, count, submits, fence) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit2(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let real: QueueSubmit2 = unsafe { std::mem::transmute(real_for(dev, |r| r.queue_submit2)) };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, || unsafe { real(queue, count, submits, fence) });
        }
        unsafe { real(queue, count, submits, fence) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit2_khr(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let real: QueueSubmit2 = unsafe { std::mem::transmute(real_for(dev, |r| r.queue_submit2_khr)) };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, || unsafe { real(queue, count, submits, fence) });
        }
        unsafe { real(queue, count, submits, fence) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit2_export(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, || unsafe { X_QUEUE_SUBMIT2.get().unwrap().call(queue, count, submits, fence) });
        }
        unsafe { X_QUEUE_SUBMIT2.get().unwrap().call(queue, count, submits, fence) }
    }
}

/// PeerParty's views and framebuffers of a swap chain's images go before it does, once
/// the overlay's draws into them and the session's copies of them are done. Returns
/// `true` when `swap` was a PeerParty-owned virtual swapchain (so the caller must skip
/// the real driver's `vkDestroySwapchainKHR`).
pub(super) fn forget_swapchain(dev: usize, swap: u64) -> bool {
    forget_window(&[swap]);
    let mut w = crate::sys::lock(&WORLD);
    let world = &mut *w;
    let vsc = world.virtual_swaps.remove(&swap);
    let was_virtual = vsc.is_some();
    if was_virtual {
        virtual_swapchain::sync_has_virtual_swapchain(world);
    }
    let s = world.swaps.remove(&swap);
    if let Some(d) = world.devices.get_mut(&dev) {
        if let Some(c) = d.capture.as_mut() {
            c.idle(d.funcs.as_ref(), dev);
        }
        if let Some(fx) = d.funcs.as_ref() {
            let fences: Vec<u64> = d
                .pools
                .values()
                .flat_map(|p| p.1.iter().map(|r| r.1))
                .collect();
            if !fences.is_empty() {
                unsafe {
                    (fx.wait_fences)(dev, fences.len() as u32, fences.as_ptr(), 1, 1_000_000_000)
                };
            }
            if let Some(s) = s {
                destroy_targets(fx, dev, s.targets);
            }
            if let Some(vsc) = vsc {
                vsc.destroy(fx, dev);
            }
        }
    }
    was_virtual
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_device(dev: usize, alloc: usize) {
        let real: DestroyDevice = unsafe { std::mem::transmute(real_for(Some(dev), |r| r.destroy_device)) };
        let _ = std::panic::catch_unwind(|| forget_device(dev));
        unsafe { real(dev, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_device_export(dev: usize, alloc: usize) {
        let _ = std::panic::catch_unwind(|| forget_device(dev));
        unsafe { X_DESTROY_DEVICE.get().unwrap().call(dev, alloc) }
    }
}

/// Everything PeerParty made on a device goes before it does (after it's idle), with
/// what it knew of its queues and swap chains.
pub(super) fn forget_device(dev: usize) {
    let (d, swaps, vswaps, removed_queues) = {
        let mut w = crate::sys::lock(&WORLD);
        let Some(d) = w.devices.remove(&dev) else {
            return;
        };
        let mut removed_queues = Vec::new();
        w.queues.retain(|&q, info| {
            if info.0 == dev {
                removed_queues.push(q);
                false
            } else {
                true
            }
        });
        let ids: Vec<u64> = w
            .swaps
            .iter()
            .filter(|(_, s)| s.dev == dev)
            .map(|(id, _)| *id)
            .collect();
        let swaps: Vec<Swap> = ids.iter().filter_map(|id| w.swaps.remove(id)).collect();
        let vids: Vec<u64> = w
            .virtual_swaps
            .iter()
            .filter(|(_, v)| v.dev == dev)
            .map(|(id, _)| *id)
            .collect();
        let vswaps: Vec<virtual_swapchain::VirtualSwapchain> = vids
            .iter()
            .filter_map(|id| w.virtual_swaps.remove(id))
            .collect();
        virtual_swapchain::sync_has_virtual_swapchain(&w);
        forget_window(&ids);
        (d, swaps, vswaps, removed_queues)
    };
    let drew = d.gfx.is_some();
    let copied = d.capture.as_ref().is_some_and(|c| c.made_anything()) || !vswaps.is_empty();
    d.destroy(dev, swaps, vswaps);
    QUEUE_DEVS.write().retain(|_, d| *d != dev);
    virtual_swapchain::forget_queue_submit_locks(&removed_queues);
    DEV_REAL.write().remove(&dev);
    if drew || copied {
        log!(
            "video: the game destroyed a Vulkan device; what PeerParty made on it (the overlay's objects, the frames' copies) went first"
        );
    }
}

/// When a Vulkan frame was last presented, in milliseconds since `BASE` (0: never).
pub(super) static LAST_PRESENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) static BASE: OnceLock<std::time::Instant> = OnceLock::new();

pub(super) fn now_ms() -> u64 {
    BASE.get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1
}

pub(super) fn note_present() {
    LAST_PRESENT.store(now_ms(), std::sync::atomic::Ordering::Relaxed);
}

/// Whether a Vulkan swap chain presented in the last second.
pub fn presented_recently() -> bool {
    let t = LAST_PRESENT.load(std::sync::atomic::Ordering::Relaxed);
    t != 0 && now_ms().saturating_sub(t) < 1000
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_present(queue: usize, info: *const PresentInfo) -> i32 {
        let dev = device_for_queue(queue);
        let real: QueuePresent = unsafe { std::mem::transmute(real_for(dev, |r| r.present)) };
        presenting(&|q, i| unsafe { real(q, i) }, queue, info)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_present_export(queue: usize, info: *const PresentInfo) -> i32 {
        presenting(&|q, i| unsafe { X_PRESENT.get().unwrap().call(q, i) }, queue, info)
    }
}

pub(super) fn merge_present_result(acc: i32, item: i32) -> i32 {
    if acc < 0 {
        acc
    } else if item < 0 {
        item
    } else if acc != VK_SUCCESS {
        acc
    } else {
        item
    }
}

/// The overlay drawn into the image, then the image copied for the session's window (or,
/// for a virtual swapchain, released directly to `VK_QUEUE_FAMILY_EXTERNAL` with the shared
/// timeline fence signalled and real WSI present skipped).
pub(super) fn presenting(
    real: &dyn Fn(usize, *const PresentInfo) -> i32,
    queue: usize,
    info: *const PresentInfo,
) -> i32 {
    if info.is_null() {
        return real(queue, info);
    }
    note_present();
    super::super::presented();
    let i = unsafe { &*info };

    if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire)
        && i.swap_count > 0
        && !i.swaps.is_null()
        && !i.indices.is_null()
    {
        let count = i.swap_count as usize;
        let mut virtual_items: Vec<(usize, u64, usize)> = Vec::new();
        let mut real_indices: Vec<usize> = Vec::new();
        {
            let w = crate::sys::lock(&WORLD);
            for idx in 0..count {
                let sc = unsafe { *i.swaps.add(idx) };
                let img_idx = unsafe { *i.indices.add(idx) } as usize;
                if w.virtual_swaps.contains_key(&sc) {
                    virtual_items.push((idx, sc, img_idx));
                } else {
                    real_indices.push(idx);
                }
            }
        }
        if !virtual_items.is_empty() {
            let mut overall_res = VK_SUCCESS;
            let mut orig_waits_consumed = false;
            let mut carry_wait_sem: Option<u64> = None;
            let has_real = !real_indices.is_empty();

            for (v_pos, &(batch_i, sc, slot_idx)) in virtual_items.iter().enumerate() {
                if !virtual_swapchain::check_presentable(sc, slot_idx) {
                    if !i.results.is_null() {
                        unsafe { *i.results.add(batch_i) = VK_ERROR_OUT_OF_DATE_KHR };
                    }
                    overall_res = merge_present_result(overall_res, VK_ERROR_OUT_OF_DATE_KHR);
                    continue;
                }
                let need_signal_sem = has_real || (v_pos + 1 < virtual_items.len());
                let carried = if orig_waits_consumed {
                    carry_wait_sem.take()
                } else {
                    None
                };
                let (base_wait_count, base_waits) = if !orig_waits_consumed {
                    (i.wait_count, i.waits)
                } else if let Some(ref sem) = carried {
                    (1u32, sem as *const u64)
                } else {
                    (0u32, std::ptr::null())
                };
                let slot_u32 = slot_idx as u32;
                let single_info = PresentInfo {
                    s_type: i.s_type,
                    next: 0,
                    wait_count: base_wait_count,
                    waits: base_waits,
                    swap_count: 1,
                    swaps: &sc,
                    indices: &slot_u32,
                    results: std::ptr::null_mut(),
                };
                let drew = std::panic::catch_unwind(|| draw(queue, &single_info))
                    .ok()
                    .flatten();
                if drew.is_some() {
                    super::super::drew("Vulkan");
                    orig_waits_consumed = true;
                }
                let (wait_count, waits) = match drew.as_ref() {
                    Some(sem) => (1u32, sem as *const u64),
                    None => (base_wait_count, base_waits),
                };
                let (item_res, next_sem) = std::panic::catch_unwind(|| {
                    virtual_swapchain::present_slot(
                        queue,
                        sc,
                        slot_idx,
                        wait_count,
                        waits,
                        need_signal_sem,
                    )
                })
                .unwrap_or((VK_ERROR_OUT_OF_DATE_KHR, None));
                if item_res >= 0 {
                    orig_waits_consumed = true;
                    carry_wait_sem = next_sem;
                } else if drew.is_some() {
                    // Overlay already consumed the wait semaphores and signalled `drew`;
                    // keep it in the chain for any remaining swapchains in this batch.
                    carry_wait_sem = drew;
                } else if carried.is_some() {
                    carry_wait_sem = carried;
                }
                if !i.results.is_null() {
                    unsafe { *i.results.add(batch_i) = item_res };
                }
                overall_res = merge_present_result(overall_res, item_res);
            }

            if has_real {
                let real_swaps: Vec<u64> = real_indices
                    .iter()
                    .map(|&idx| unsafe { *i.swaps.add(idx) })
                    .collect();
                let real_img_indices: Vec<u32> = real_indices
                    .iter()
                    .map(|&idx| unsafe { *i.indices.add(idx) })
                    .collect();
                let mut real_results = vec![VK_SUCCESS; real_indices.len()];
                let carried = if orig_waits_consumed {
                    carry_wait_sem.take()
                } else {
                    None
                };
                let (wait_count, waits) = if !orig_waits_consumed {
                    (i.wait_count, i.waits)
                } else if let Some(ref sem) = carried {
                    (1u32, sem as *const u64)
                } else {
                    (0u32, std::ptr::null())
                };
                let filtered = PresentInfo {
                    s_type: i.s_type,
                    next: i.next,
                    wait_count,
                    waits,
                    swap_count: real_swaps.len() as u32,
                    swaps: real_swaps.as_ptr(),
                    indices: real_img_indices.as_ptr(),
                    results: if i.results.is_null() {
                        std::ptr::null_mut()
                    } else {
                        real_results.as_mut_ptr()
                    },
                };
                let real_res =
                    virtual_swapchain::with_queue_submit_lock(queue, || real(queue, &filtered));
                if !i.results.is_null() {
                    for (r_pos, &batch_i) in real_indices.iter().enumerate() {
                        unsafe { *i.results.add(batch_i) = real_results[r_pos] };
                    }
                }
                overall_res = merge_present_result(overall_res, real_res);
            }
            super::super::capture::pace();
            return overall_res;
        }
    }

    let drew = std::panic::catch_unwind(|| draw(queue, i)).ok().flatten();
    if drew.is_some() {
        super::super::drew("Vulkan");
    }
    let copied = std::panic::catch_unwind(|| vkcapture::capture(queue, i, drew))
        .ok()
        .flatten();
    let call_real = |p: *const PresentInfo| {
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire)
            && !virtual_swapchain::in_internal_submit()
        {
            virtual_swapchain::with_queue_submit_lock(queue, || real(queue, p))
        } else {
            real(queue, p)
        }
    };
    let r = match copied.or(drew) {
        Some(sem) => {
            let changed = PresentInfo {
                s_type: i.s_type,
                next: i.next,
                wait_count: 1,
                waits: &sem,
                swap_count: i.swap_count,
                swaps: i.swaps,
                indices: i.indices,
                results: i.results,
            };
            call_real(&changed)
        }
        None => call_real(info),
    };
    super::super::capture::pace();
    r
}
