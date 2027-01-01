use std::ffi::{CStr, c_char};

use super::Blitter;
#[cfg(unix)]
use super::dmabuf_import::*;
use super::ffi::*;
use crate::vkfn;

type QueueFamiliesFn = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);

fn enumerate_physical_devices(vk: &Vk, instance: usize) -> Option<(Vec<usize>, QueueFamiliesFn)> {
    type Enumerate = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
    let enumerate = vkfn!(
        vk.instance_fn(instance, c"vkEnumeratePhysicalDevices"),
        Enumerate
    )?;
    let families = vkfn!(
        vk.instance_fn(instance, c"vkGetPhysicalDeviceQueueFamilyProperties"),
        QueueFamiliesFn
    )?;
    let mut n = 0u32;
    // SAFETY: `instance` is valid and a null output buffer queries the physical device count.
    unsafe { enumerate(instance, &mut n, std::ptr::null_mut()) };
    if n == 0 {
        return None;
    }
    let mut physs = vec![0usize; n as usize];
    // SAFETY: `physs` has length `n` matching the queried physical device count.
    unsafe { enumerate(instance, &mut n, physs.as_mut_ptr()) };
    physs.truncate(n as usize);
    Some((physs, families))
}

#[cfg(unix)]
pub(super) struct ProbedDmabufExts {
    pub(super) ext_flags: DmabufExt,
    pub(super) extra_exts: Vec<&'static CStr>,
    pub(super) has_ext_sem_fd: bool,
}

#[cfg(unix)]
pub(super) fn probe_dmabuf_device_exts(vk: &Vk, instance: usize, phys: usize) -> ProbedDmabufExts {
    use peerparty_vk_proto::vk_ffi::{VK_MAX_EXTENSION_NAME_SIZE, VkExtensionProperties};
    type EnumDevExts = unsafe extern "system" fn(
        usize,
        *const c_char,
        *mut u32,
        *mut VkExtensionProperties,
    ) -> i32;
    let mut ext_flags = DmabufExt::default();
    let mut extra_exts = Vec::new();
    let mut has_ext_sem_fd = false;
    if let Some(enum_exts) = vkfn!(
        vk.instance_fn(instance, c"vkEnumerateDeviceExtensionProperties"),
        EnumDevExts
    ) {
        let mut ec = 0u32;
        // SAFETY: `phys` is a valid physical device handle and a null buffer queries the extension count.
        if unsafe { enum_exts(phys, std::ptr::null(), &mut ec, std::ptr::null_mut()) } == 0
            && ec > 0
        {
            let mut props = vec![
                VkExtensionProperties {
                    extension_name: [0; VK_MAX_EXTENSION_NAME_SIZE],
                    spec_version: 0
                };
                ec as usize
            ];
            // SAFETY: `props` has length `ec` matching the queried device extension count.
            if unsafe { enum_exts(phys, std::ptr::null(), &mut ec, props.as_mut_ptr()) } == 0 {
                let mut has_ext_mem = false;
                let mut has_ext_mem_fd = false;
                let mut has_dma_buf = false;
                let mut has_fmt_list = false;
                let mut has_drm_mod = false;
                for p in props.iter().take(ec as usize) {
                    // SAFETY: Vulkan guarantees `extension_name` is a NUL-terminated C string within `VK_MAX_EXTENSION_NAME_SIZE`.
                    let name = unsafe { CStr::from_ptr(p.extension_name.as_ptr()) };
                    if name == c"VK_KHR_external_memory" {
                        has_ext_mem = true;
                    } else if name == c"VK_KHR_external_memory_fd" {
                        has_ext_mem_fd = true;
                    } else if name == c"VK_EXT_external_memory_dma_buf" {
                        has_dma_buf = true;
                    } else if name == c"VK_KHR_image_format_list" {
                        has_fmt_list = true;
                    } else if name == c"VK_EXT_image_drm_format_modifier" {
                        has_drm_mod = true;
                    } else if name == c"VK_KHR_external_semaphore_fd" {
                        has_ext_sem_fd = true;
                    }
                }

                if has_ext_mem {
                    extra_exts.push(c"VK_KHR_external_memory");
                }
                if has_ext_mem_fd {
                    extra_exts.push(c"VK_KHR_external_memory_fd");
                    ext_flags.external_memory_fd = true;
                }
                if has_dma_buf {
                    extra_exts.push(c"VK_EXT_external_memory_dma_buf");
                    ext_flags.external_memory_dma_buf = true;
                }
                if has_dma_buf && has_drm_mod && has_fmt_list {
                    extra_exts.push(c"VK_KHR_image_format_list");
                    extra_exts.push(c"VK_EXT_image_drm_format_modifier");
                    ext_flags.image_drm_format_modifier = true;
                }
                if has_ext_sem_fd {
                    extra_exts.push(c"VK_KHR_external_semaphore_fd");
                }
            }
        }
    }
    ProbedDmabufExts {
        ext_flags,
        extra_exts,
        has_ext_sem_fd,
    }
}

/// Probes the default Linux graphics physical device's DMA-BUF import capabilities
/// without opening a window surface, so `DmabufReceiver` sockets can advertise
/// `DmabufMsg::HostCaps` immediately to early-connecting game processes before the
/// compositor window finishes opening.
#[cfg(unix)]
pub fn probe_host_dmabuf_caps() -> Option<peerparty_vk_proto::dmabuf::DmabufHostCaps> {
    let vk = Vk::load()?;
    type CreateInstance = unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
    let create_instance = vkfn!(vk.instance_fn(0, c"vkCreateInstance"), CreateInstance)?;
    let mut instance = 0usize;
    let apis = [(1u32 << 22) | (1u32 << 12), 1u32 << 22];
    for api in apis {
        let app = AppInfo {
            s_type: 0,
            next: 0,
            name: c"PeerParty".as_ptr(),
            version: 1,
            engine: std::ptr::null(),
            engine_version: 0,
            api,
        };
        let ii = InstanceInfo {
            s_type: 1,
            next: 0,
            flags: 0,
            app: &app,
            layer_count: 0,
            layers: 0,
            ext_count: 0,
            exts: std::ptr::null(),
        };
        // SAFETY: `create_instance` is loaded from the Vulkan loader and `ii` / `app` remain valid for this call.
        if unsafe { create_instance(&ii, 0, &mut instance) } == 0 && instance != 0 {
            break;
        }
        instance = 0;
    }
    if instance == 0 {
        return None;
    }
    let destroy_instance = vkfn!(
        vk.instance_fn(instance, c"vkDestroyInstance"),
        unsafe extern "system" fn(usize, usize)
    )?;
    struct InstanceGuard {
        instance: usize,
        destroy: unsafe extern "system" fn(usize, usize),
    }
    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            // SAFETY: `self.instance` was created by `vkCreateInstance` and is destroyed once when the guard drops.
            unsafe { (self.destroy)(self.instance, 0) };
        }
    }
    let _guard = InstanceGuard {
        instance,
        destroy: destroy_instance,
    };

    let (physs, families) = enumerate_physical_devices(&vk, instance)?;
    let phys = physs.into_iter().find(|&p| {
        let mut fc = 0u32;
        // SAFETY: `p` is a valid physical device and a null output buffer queries the queue family count.
        unsafe { families(p, &mut fc, std::ptr::null_mut()) };
        if fc == 0 {
            return false;
        }
        let mut props = vec![[0u32; 6]; fc as usize];
        // SAFETY: `props` has length `fc` matching the queried queue family count.
        unsafe { families(p, &mut fc, props.as_mut_ptr()) };
        (0..fc).any(|f| props.get(f as usize).is_some_and(|prop| prop[0] & 1 != 0))
    })?;

    let probed = probe_dmabuf_device_exts(&vk, instance, phys);
    query_host_dmabuf_caps(
        &vk,
        instance,
        phys,
        probed.ext_flags.external_memory_fd && probed.ext_flags.external_memory_dma_buf,
        probed.ext_flags.image_drm_format_modifier,
    )
}

pub(super) struct CreatedDevice {
    pub(super) dev: usize,
    #[cfg(unix)]
    pub(super) dmabuf_ext: DmabufExt,
    #[cfg(unix)]
    pub(super) want_ext_sem_fd: bool,
}

impl Blitter {
    pub(super) fn pick_physical_device_and_queue(
        vk: &Vk,
        instance: usize,
        surface: u64,
        can_present: &impl Fn(&Vk, usize, usize, u32, u64) -> bool,
    ) -> Option<(usize, u32)> {
        let (physs, families) = enumerate_physical_devices(vk, instance)?;
        let get_props = vkfn!(
            vk.instance_fn(instance, c"vkGetPhysicalDeviceProperties"),
            unsafe extern "system" fn(usize, *mut u8)
        );
        physs
            .into_iter()
            .filter_map(|p| {
                let mut fc = 0u32;
                // SAFETY: `p` is a valid physical device and a null output buffer queries the queue family count.
                unsafe { families(p, &mut fc, std::ptr::null_mut()) };
                let mut props = vec![[0u32; 6]; fc as usize];
                // SAFETY: `props` has length `fc` matching the queried queue family count.
                unsafe { families(p, &mut fc, props.as_mut_ptr()) };
                let family = (0..fc).find(|&f| {
                    props.get(f as usize).is_some_and(|prop| prop[0] & 1 != 0)
                        && can_present(vk, instance, p, f, surface)
                })?;
                let score = if let Some(gp) = get_props {
                    // `VkPhysicalDeviceProperties` is ~824 bytes; `deviceType` is a `u32` at offset 16.
                    #[repr(align(8))]
                    struct AlignedProps([u8; 1024]);
                    let mut raw = AlignedProps([0u8; 1024]);
                    // SAFETY: `p` is a valid physical device and `raw` is 8-byte aligned and large enough for `VkPhysicalDeviceProperties`.
                    unsafe { gp(p, raw.0.as_mut_ptr()) };
                    let device_type = raw
                        .0
                        .get(16..20)
                        .and_then(|b| b.first_chunk::<4>())
                        .map_or(0, |&b| u32::from_ne_bytes(b));
                    match device_type {
                        2 => 4, // VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU
                        1 => 3, // VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
                        3 => 2, // VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU
                        4 => 1, // VK_PHYSICAL_DEVICE_TYPE_CPU
                        _ => 0,
                    }
                } else {
                    0
                };
                Some((score, p, family))
            })
            .max_by_key(|&(score, _, _)| score)
            .map(|(_, p, f)| (p, f))
    }

    pub(super) fn create_device_with_fallback(
        vk: &Vk,
        instance: usize,
        phys: usize,
        family: u32,
        device_exts: &[&CStr],
    ) -> Option<CreatedDevice> {
        let priority = 1.0f32;
        let qi = QueueInfo {
            s_type: 2,
            next: 0,
            flags: 0,
            family,
            count: 1,
            priorities: &priority,
        };
        let base_exts: Vec<*const c_char> = device_exts.iter().map(|e| e.as_ptr()).collect();
        #[cfg(unix)]
        let (mut dmabuf_ext, mut exts, mut want_ext_sem_fd) = {
            let probed = probe_dmabuf_device_exts(vk, instance, phys);
            let mut all_exts = base_exts.clone();
            for ext in probed.extra_exts {
                if !device_exts.contains(&ext) {
                    all_exts.push(ext.as_ptr());
                }
            }
            (probed.ext_flags, all_exts, probed.has_ext_sem_fd)
        };
        #[cfg(not(unix))]
        let exts = base_exts;
        let make_device_info = |exts: &[*const c_char]| DeviceInfo {
            s_type: 3,
            next: 0,
            flags: 0,
            queue_count: 1,
            queues: &qi,
            layer_count: 0,
            layers: 0,
            ext_count: exts.len() as u32,
            exts: exts.as_ptr(),
            features: 0,
        };
        let di = make_device_info(&exts);
        type CreateDevice =
            unsafe extern "system" fn(usize, *const DeviceInfo, usize, *mut usize) -> i32;
        let create_device = vkfn!(vk.instance_fn(instance, c"vkCreateDevice"), CreateDevice)?;
        let mut dev = 0usize;
        // SAFETY: `phys` is a valid physical device and `di` / `qi` / `exts` remain valid for this call.
        if unsafe { create_device(phys, &di, 0, &mut dev) } != 0 || dev == 0 {
            #[cfg(unix)]
            if exts.len() > base_exts.len() {
                exts = base_exts;
                dmabuf_ext = DmabufExt::default();
                want_ext_sem_fd = false;
                let di_base = make_device_info(&exts);
                // SAFETY: `phys` is valid and `di_base` / `qi` / `exts` remain valid for this retry.
                if unsafe { create_device(phys, &di_base, 0, &mut dev) } != 0 || dev == 0 {
                    return None;
                }
            } else {
                return None;
            }
            #[cfg(not(unix))]
            return None;
        }
        #[cfg(unix)]
        return Some(CreatedDevice {
            dev,
            dmabuf_ext,
            want_ext_sem_fd,
        });
        #[cfg(not(unix))]
        Some(CreatedDevice { dev })
    }

    pub(super) fn create_sync_and_cmds(
        fx: &DeviceFns,
        dev: usize,
        family: u32,
    ) -> Option<(u64, [u64; FRAMES], [usize; FRAMES])> {
        let mut pool = 0u64;
        let mut fences = [0u64; FRAMES];
        let mut cmds = [0usize; FRAMES];
        let pool_info: [usize; 3] = [39, 0, 0x2 | (family as usize) << 32];
        let fence_info: [usize; 3] = [8, 0, 1];
        // SAFETY: `dev` is a valid device and `pool_info` has the layout of `VkCommandPoolCreateInfo`.
        if unsafe { (fx.create_pool)(dev, &pool_info, 0, &mut pool) } != 0 {
            return None;
        }
        for fence in &mut fences {
            // SAFETY: `dev` is valid and `fence_info` has the layout of `VkFenceCreateInfo` (signaled).
            if unsafe { (fx.create_fence)(dev, &fence_info, 0, fence) } != 0 {
                // SAFETY: Destroys any fences and the pool already created above on error.
                unsafe {
                    for f in fences {
                        if f != 0 {
                            (fx.destroy_fence)(dev, f, 0);
                        }
                    }
                    (fx.destroy_pool)(dev, pool, 0);
                }
                return None;
            }
        }
        let ai = AllocInfo {
            s_type: 40,
            next: 0,
            pool,
            level: 0,
            count: FRAMES as u32,
        };
        // SAFETY: `dev` and `pool` are valid and `cmds` has length `FRAMES` matching `ai.count`.
        if unsafe { (fx.alloc_cmd)(dev, &ai, cmds.as_mut_ptr()) } != 0 {
            // SAFETY: Destroys the fences and command pool created above on error.
            unsafe {
                for f in fences {
                    (fx.destroy_fence)(dev, f, 0);
                }
                (fx.destroy_pool)(dev, pool, 0);
            }
            return None;
        }
        Some((pool, fences, cmds))
    }
}
