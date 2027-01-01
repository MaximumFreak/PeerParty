//! Vulkan KHR/EXT/NV extension hook wrappers for virtual swapchain compatibility.

use peerparty_vk_proto::vk_ffi::{
    VkCalibratedTimestampInfoKHR, VkGetLatencyMarkerInfoNV, VkHdrMetadataEXT, VkLatencySleepInfoNV,
    VkPastPresentationTimingInfoEXT, VkPastPresentationTimingPropertiesEXT,
    VkReleaseSwapchainImagesInfoEXT, VkSemaphoreSignalInfo, VkSwapchainTimeDomainPropertiesEXT,
    VkSwapchainTimingPropertiesEXT,
};
use peerparty_vk_proto::vk_swapchain::calibrated_timestamp_swapchain;

use super::super::*;
use super::{
    DispatchFn, GetCalibratedTimestamps, GetLatencyTimings, GetPastPresentationTiming,
    GetSwapchainTimeDomainProperties, GetSwapchainTimingProperties, LatencySleep,
    ReleaseSwapchainImages, SetHdrMetadata, SetLatencyMarker, SetLatencySleepMode,
    SetSwapchainPresentTimingQueueSize, WaitForPresent, WaitForPresent2, real_for,
};

fn release_swapchain_images_impl(
    dev: usize,
    info: *const VkReleaseSwapchainImagesInfoEXT,
    slot: DispatchFn,
) -> i32 {
    if info.is_null()
        || !info.is_aligned()
        || !crate::sys::win::readable(info as usize, size_of::<VkReleaseSwapchainImagesInfoEXT>())
    {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    // SAFETY: Caller checked `info` is non-null, aligned, and verified readable.
    let rel = unsafe { *info };
    const MAX_RELEASE_SWAPCHAIN_IMAGES: usize = 256;
    if rel.swapchain != 0 {
        let count = rel.image_index_count as usize;
        let indices: &[u32] = if count > 0 {
            let Some(byte_len) = count.checked_mul(size_of::<u32>()) else {
                return VK_ERROR_INITIALIZATION_FAILED;
            };
            if count > MAX_RELEASE_SWAPCHAIN_IMAGES
                || rel.p_image_indices.is_null()
                || !rel.p_image_indices.is_aligned()
                || !crate::sys::win::readable(rel.p_image_indices as usize, byte_len)
            {
                return VK_ERROR_INITIALIZATION_FAILED;
            }
            // SAFETY: `p_image_indices` passed `readable` check for `count * size_of::<u32>()` bytes.
            let Some(slice) = (unsafe {
                crate::sys::ffi::bounded_slice(
                    rel.p_image_indices,
                    count,
                    MAX_RELEASE_SWAPCHAIN_IMAGES,
                )
            }) else {
                return VK_ERROR_INITIALIZATION_FAILED;
            };
            slice
        } else {
            &[]
        };
        if std::panic::catch_unwind(|| virtual_swapchain::release_images(rel.swapchain, indices))
            .unwrap_or(false)
        {
            return VK_SUCCESS;
        }
    }
    let pfn = real_for(Some(dev), slot);
    if pfn == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    // SAFETY: `pfn` was captured from Vulkan for `slot` (`ReleaseSwapchainImages`).
    let real: ReleaseSwapchainImages = unsafe { std::mem::transmute(pfn) };
    // SAFETY: Forwarding original Vulkan arguments unchanged.
    unsafe { real(dev, info) }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn release_swapchain_images_ext(
        dev: usize,
        info: *const VkReleaseSwapchainImagesInfoEXT,
    ) -> i32 {
        release_swapchain_images_impl(dev, info, DispatchFn::ReleaseSwapchainImagesExt)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn release_swapchain_images_khr(
        dev: usize,
        info: *const VkReleaseSwapchainImagesInfoEXT,
    ) -> i32 {
        release_swapchain_images_impl(dev, info, DispatchFn::ReleaseSwapchainImagesKhr)
    }
}

macro_rules! virtual_noop_detour {
    ($fn_name:ident, $slot:expr, $ty:ty, ($($arg:ident: $arg_ty:ty),* $(,)?)) => {
        crate::sys::ffi::ffi_fn! {
            pub(super) unsafe extern "system" fn $fn_name(
                dev: usize,
                swapchain: u64,
                $($arg: $arg_ty,)*
            ) {
                if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain))
                    .unwrap_or(false)
                {
                    return;
                }
                let pfn = real_for(Some(dev), $slot);
                if pfn == 0 {
                    return;
                }
                // SAFETY: `pfn` was captured from Vulkan for `$slot`.
                let real: $ty = unsafe { std::mem::transmute(pfn) };
                // SAFETY: Forwarding original Vulkan arguments unchanged.
                unsafe { real(dev, swapchain, $($arg,)*) };
            }
        }
    };
    ($fn_name:ident, $slot:expr, $ty:ty, ($($arg:ident: $arg_ty:ty),* $(,)?) -> i32) => {
        crate::sys::ffi::ffi_fn! {
            pub(super) unsafe extern "system" fn $fn_name(
                dev: usize,
                swapchain: u64,
                $($arg: $arg_ty,)*
            ) -> i32 {
                if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain))
                    .unwrap_or(false)
                {
                    return VK_SUCCESS;
                }
                let pfn = real_for(Some(dev), $slot);
                if pfn == 0 {
                    return VK_ERROR_INITIALIZATION_FAILED;
                }
                // SAFETY: `pfn` was captured from Vulkan for `$slot`.
                let real: $ty = unsafe { std::mem::transmute(pfn) };
                // SAFETY: Forwarding original Vulkan arguments unchanged.
                unsafe { real(dev, swapchain, $($arg,)*) }
            }
        }
    };
}

virtual_noop_detour!(
    wait_for_present_khr,
    DispatchFn::WaitForPresentKhr,
    WaitForPresent,
    (present_id: u64, timeout: u64) -> i32
);

virtual_noop_detour!(
    wait_for_present2_khr,
    DispatchFn::WaitForPresent2Khr,
    WaitForPresent2,
    (info: *const std::ffi::c_void) -> i32
);

virtual_noop_detour!(
    set_swapchain_present_timing_queue_size_ext,
    DispatchFn::SetSwapchainPresentTimingQueueSizeExt,
    SetSwapchainPresentTimingQueueSize,
    (size: u32) -> i32
);

virtual_noop_detour!(
    set_latency_sleep_mode_nv,
    DispatchFn::SetLatencySleepModeNv,
    SetLatencySleepMode,
    (info: *const std::ffi::c_void) -> i32
);

virtual_noop_detour!(
    set_latency_marker_nv,
    DispatchFn::SetLatencyMarkerNv,
    SetLatencyMarker,
    (info: *const std::ffi::c_void)
);

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_timing_properties_ext(
        dev: usize,
        swapchain: u64,
        props: *mut VkSwapchainTimingPropertiesEXT,
        counter: *mut u64,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !props.is_null()
                && props.is_aligned()
                && crate::sys::win::writable(
                    props as usize,
                    size_of::<VkSwapchainTimingPropertiesEXT>(),
                )
            {
                // SAFETY: `props` is non-null, aligned, and verified writable.
                unsafe {
                    (*props).refresh_duration = 0;
                    (*props).refresh_interval = 0;
                }
            }
            if !counter.is_null()
                && counter.is_aligned()
                && crate::sys::win::writable(counter as usize, size_of::<u64>())
            {
                // SAFETY: `counter` is non-null, aligned, and verified writable.
                unsafe { *counter = 1 };
            }
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetSwapchainTimingPropertiesExt);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkGetSwapchainTimingPropertiesEXT`.
        let real: GetSwapchainTimingProperties = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, swapchain, props, counter) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_time_domain_properties_ext(
        dev: usize,
        swapchain: u64,
        props: *mut VkSwapchainTimeDomainPropertiesEXT,
        counter: *mut u64,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !props.is_null()
                && props.is_aligned()
                && crate::sys::win::writable(
                    props as usize,
                    size_of::<VkSwapchainTimeDomainPropertiesEXT>(),
                )
            {
                // SAFETY: `props` is non-null, aligned, and verified writable.
                unsafe { (*props).time_domain_count = 0 };
            }
            if !counter.is_null()
                && counter.is_aligned()
                && crate::sys::win::writable(counter as usize, size_of::<u64>())
            {
                // SAFETY: `counter` is non-null, aligned, and verified writable.
                unsafe { *counter = 1 };
            }
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetSwapchainTimeDomainPropertiesExt);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkGetSwapchainTimeDomainPropertiesEXT`.
        let real: GetSwapchainTimeDomainProperties = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, swapchain, props, counter) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_past_presentation_timing_ext(
        dev: usize,
        info: *const VkPastPresentationTimingInfoEXT,
        props: *mut VkPastPresentationTimingPropertiesEXT,
    ) -> i32 {
        if !info.is_null()
            && info.is_aligned()
            && crate::sys::win::readable(info as usize, size_of::<VkPastPresentationTimingInfoEXT>())
        {
            // SAFETY: `info` is non-null, aligned, and verified readable.
            let sc = unsafe { (*info).swapchain };
            if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(sc)).unwrap_or(false) {
                if !props.is_null()
                    && props.is_aligned()
                    && crate::sys::win::writable(
                        props as usize,
                        size_of::<VkPastPresentationTimingPropertiesEXT>(),
                    )
                {
                    // SAFETY: `props` is non-null, aligned, and verified writable.
                    unsafe {
                        (*props).timing_properties_counter = 1;
                        (*props).time_domains_counter = 1;
                        (*props).presentation_timing_count = 0;
                    }
                }
                return VK_SUCCESS;
            }
        }
        let pfn = real_for(Some(dev), DispatchFn::GetPastPresentationTimingExt);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkGetPastPresentationTimingEXT`.
        let real: GetPastPresentationTiming = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, info, props) }
    }
}

/// Shared implementation for `vkGetCalibratedTimestampsKHR` and `vkGetCalibratedTimestampsEXT`.
///
/// # Safety
/// `infos` must be valid for `timestamp_count` reads when non-null, and `timestamps` /
/// `max_deviation` must be valid writable pointers when non-null.
unsafe fn get_calibrated_timestamps_common(
    dev: usize,
    timestamp_count: u32,
    infos: *const VkCalibratedTimestampInfoKHR,
    timestamps: *mut u64,
    max_deviation: *mut u64,
    which: DispatchFn,
) -> i32 {
    const MAX_CALIBRATED_TIMESTAMPS: usize = 64;
    if !infos.is_null() && timestamp_count > 0 {
        let count = timestamp_count as usize;
        let infos_ok = count <= MAX_CALIBRATED_TIMESTAMPS
            && infos.is_aligned()
            && count
                .checked_mul(size_of::<VkCalibratedTimestampInfoKHR>())
                .is_some_and(|n| crate::sys::win::readable(infos as usize, n));
        if infos_ok {
            let mut has_virtual = false;
            for i in 0..count {
                // SAFETY: `infos` is non-null, aligned, and verified readable for `count` elements.
                let p_next = unsafe { (*infos.add(i)).p_next };
                // SAFETY: `p_next` is a Vulkan struct chain head or null.
                if let Some(sc) = unsafe { calibrated_timestamp_swapchain(p_next) }
                    && std::panic::catch_unwind(|| virtual_swapchain::is_virtual(sc))
                        .unwrap_or(false)
                {
                    has_virtual = true;
                    break;
                }
            }
            if has_virtual {
                if !timestamps.is_null()
                    && timestamps.is_aligned()
                    && count
                        .checked_mul(size_of::<u64>())
                        .is_some_and(|n| crate::sys::win::writable(timestamps as usize, n))
                {
                    for i in 0..count {
                        // SAFETY: `timestamps` is non-null, aligned, and verified writable for `count` elements.
                        unsafe { *timestamps.add(i) = 0 };
                    }
                }
                if !max_deviation.is_null()
                    && max_deviation.is_aligned()
                    && crate::sys::win::writable(max_deviation as usize, size_of::<u64>())
                {
                    // SAFETY: `max_deviation` is non-null, aligned, and verified writable for a `u64`.
                    unsafe { *max_deviation = 1 };
                }
                return VK_SUCCESS;
            }
        }
    }
    let pfn = real_for(Some(dev), which);
    if pfn == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    // SAFETY: `pfn` was captured from Vulkan for `which` (`GetCalibratedTimestamps`).
    let real: GetCalibratedTimestamps = unsafe { std::mem::transmute(pfn) };
    // SAFETY: Forwarding original Vulkan arguments unchanged.
    unsafe { real(dev, timestamp_count, infos, timestamps, max_deviation) }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_calibrated_timestamps_khr(
        dev: usize,
        timestamp_count: u32,
        infos: *const VkCalibratedTimestampInfoKHR,
        timestamps: *mut u64,
        max_deviation: *mut u64,
    ) -> i32 {
        // SAFETY: Forwarding validated Vulkan FFI arguments to shared implementation.
        unsafe {
            get_calibrated_timestamps_common(
                dev,
                timestamp_count,
                infos,
                timestamps,
                max_deviation,
                DispatchFn::GetCalibratedTimestampsKhr,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_calibrated_timestamps_ext(
        dev: usize,
        timestamp_count: u32,
        infos: *const VkCalibratedTimestampInfoKHR,
        timestamps: *mut u64,
        max_deviation: *mut u64,
    ) -> i32 {
        // SAFETY: Forwarding validated Vulkan FFI arguments to shared implementation.
        unsafe {
            get_calibrated_timestamps_common(
                dev,
                timestamp_count,
                infos,
                timestamps,
                max_deviation,
                DispatchFn::GetCalibratedTimestampsExt,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn set_hdr_metadata_ext(
        dev: usize,
        swapchain_count: u32,
        swapchains: *const u64,
        metadata: *const VkHdrMetadataEXT,
    ) {
        const MAX_HDR_SWAPCHAINS: usize = 64;
        if swapchain_count == 0 || swapchains.is_null() {
            return;
        }
        let count = swapchain_count as usize;
        if count > MAX_HDR_SWAPCHAINS
            || !swapchains.is_aligned()
            || !count
                .checked_mul(size_of::<u64>())
                .is_some_and(|n| crate::sys::win::readable(swapchains as usize, n))
        {
            return;
        }
        let meta_ok = !metadata.is_null()
            && metadata.is_aligned()
            && count
                .checked_mul(size_of::<VkHdrMetadataEXT>())
                .is_some_and(|n| crate::sys::win::readable(metadata as usize, n));
        if !meta_ok {
            return;
        }
        let filtered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let w = crate::sys::lock(&STATE.world);
            let mut saw_virtual = false;
            let mut real_scs: Option<Vec<u64>> = None;
            let mut real_meta: Option<Vec<VkHdrMetadataEXT>> = None;
            for i in 0..count {
                // SAFETY: `swapchains` is non-null, aligned, and verified readable for `count` elements.
                let sc = unsafe { *swapchains.add(i) };
                let is_virtual = sc != 0 && w.virtual_swaps.contains_key(&sc);
                if is_virtual {
                    if !saw_virtual {
                        saw_virtual = true;
                        if i > 0 {
                            let mut scs = Vec::with_capacity(count - 1);
                            let mut meta = Vec::with_capacity(count - 1);
                            for j in 0..i {
                                // SAFETY: `j < i < count`; both pointers are aligned and readable for `count` items.
                                scs.push(unsafe { *swapchains.add(j) });
                                // SAFETY: `meta_ok` verified alignment and readability for `count` items.
                                meta.push(unsafe { *metadata.add(j) });
                            }
                            real_scs = Some(scs);
                            real_meta = Some(meta);
                        }
                    }
                } else if saw_virtual {
                    real_scs
                        .get_or_insert_with(|| Vec::with_capacity(count - i))
                        .push(sc);
                    real_meta
                        .get_or_insert_with(|| Vec::with_capacity(count - i))
                        // SAFETY: `meta_ok` verified alignment and readability for `count` items.
                        .push(unsafe { *metadata.add(i) });
                }
            }
            (saw_virtual, real_scs, real_meta)
        }));
        let Ok((saw_virtual, real_scs, real_meta)) = filtered else {
            return;
        };
        let pfn = real_for(Some(dev), DispatchFn::SetHdrMetadataExt);
        if pfn == 0 {
            return;
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkSetHdrMetadataEXT`.
        let real: SetHdrMetadata = unsafe { std::mem::transmute(pfn) };
        if !saw_virtual {
            // SAFETY: Forwarding original Vulkan arguments unchanged.
            unsafe { real(dev, swapchain_count, swapchains, metadata) };
            return;
        }
        if let (Some(scs), Some(meta)) = (real_scs, real_meta)
            && !scs.is_empty()
        {
            // SAFETY: `scs` and `meta` have equal length and live for the duration of the call.
            unsafe { real(dev, scs.len() as u32, scs.as_ptr(), meta.as_ptr()) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn latency_sleep_nv(
        dev: usize,
        swapchain: u64,
        info: *mut VkLatencySleepInfoNV,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !info.is_null()
                && info.is_aligned()
                && crate::sys::win::readable(info as usize, size_of::<VkLatencySleepInfoNV>())
            {
                // SAFETY: `info` is non-null, aligned, and verified readable.
                let sleep_info = unsafe { *info };
                if sleep_info.signal_semaphore != 0 {
                    let signal_fn = std::panic::catch_unwind(|| {
                        let mut world = crate::sys::lock(&STATE.world);
                        let d = world.devices.get_mut(&dev)?;
                        if d.funcs.is_none() {
                            d.funcs = super::funcs(dev);
                        }
                        d.funcs.as_ref()?.signal_semaphore
                    })
                    .ok()
                    .flatten();
                    if let Some(signal_sem) = signal_fn {
                        let sig = VkSemaphoreSignalInfo {
                            s_type: VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
                            p_next: std::ptr::null(),
                            semaphore: sleep_info.signal_semaphore,
                            value: sleep_info.value,
                        };
                        // SAFETY: `sig` is a valid stack-allocated `VkSemaphoreSignalInfo`.
                        return unsafe { signal_sem(dev, &sig) };
                    }
                }
            }
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::LatencySleepNv);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkLatencySleepNV`.
        let real: LatencySleep = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, swapchain, info) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_latency_timings_nv(
        dev: usize,
        swapchain: u64,
        info: *mut VkGetLatencyMarkerInfoNV,
    ) {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !info.is_null()
                && info.is_aligned()
                && crate::sys::win::writable(info as usize, size_of::<VkGetLatencyMarkerInfoNV>())
            {
                // SAFETY: `info` is non-null, aligned, and verified writable.
                unsafe { (*info).timing_count = 0 };
            }
            return;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetLatencyTimingsNv);
        if pfn == 0 {
            return;
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkGetLatencyTimingsNV`.
        let real: GetLatencyTimings = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, swapchain, info) };
    }
}
