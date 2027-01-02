//! Swapchain extension hooks (release images, present wait, timing, HDR metadata, latency).

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::Ordering;

use peerparty_vk_proto::vk_swapchain::calibrated_timestamp_swapchain;

use crate::ffi::ffi_fn;
use crate::vk;

use super::{DeviceState, SwapchainEntry, devices, dispatch_key};

unsafe fn release_swapchain_images_impl(
    device: vk::VkDevice,
    p_release_info: *const vk::VkReleaseSwapchainImagesInfoEXT,
    is_khr: bool,
) -> vk::VkResult {
    // SAFETY: Caller forwards valid Vulkan pointers from the outer `extern "C"` entry point.
    unsafe {
        if device.is_null() || p_release_info.is_null() {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        let info = *p_release_info;
        if state.has_virtual_swapchain.load(Ordering::Acquire) {
            let mut inner = state.inner.lock();
            if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get_mut(&info.swapchain) {
                if !info.p_image_indices.is_null() {
                    for i in 0..info.image_index_count as usize {
                        let idx = *info.p_image_indices.add(i) as usize;
                        vsc.cancel_acquired(idx);
                    }
                }
                return vk::VK_SUCCESS;
            }
        }
        let next = if is_khr {
            state
                .release_swapchain_images_khr
                .or(state.release_swapchain_images_ext)
        } else {
            state
                .release_swapchain_images_ext
                .or(state.release_swapchain_images_khr)
        };
        match next {
            Some(f) => f(device, p_release_info),
            None => vk::VK_ERROR_INITIALIZATION_FAILED,
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn release_swapchain_images_ext(
        device: vk::VkDevice,
        p_release_info: *const vk::VkReleaseSwapchainImagesInfoEXT,
    ) -> vk::VkResult {
        // SAFETY: Forwarding the Vulkan entry point arguments to `release_swapchain_images_impl`.
        unsafe { release_swapchain_images_impl(device, p_release_info, false) }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn release_swapchain_images_khr(
        device: vk::VkDevice,
        p_release_info: *const vk::VkReleaseSwapchainImagesInfoEXT,
    ) -> vk::VkResult {
        // SAFETY: Forwarding the Vulkan entry point arguments to `release_swapchain_images_impl`.
        unsafe { release_swapchain_images_impl(device, p_release_info, true) }
    }
}

fn is_virtual_swapchain(state: &DeviceState, swapchain: vk::VkSwapchainKHR) -> bool {
    if !state.has_virtual_swapchain.load(Ordering::Acquire) {
        return false;
    }
    let inner = state.inner.lock();
    matches!(
        inner.swapchains.get(&swapchain),
        Some(SwapchainEntry::Virtual(_))
    )
}

unsafe fn forward_virtual_ok<F>(
    device: vk::VkDevice,
    swapchain: vk::VkSwapchainKHR,
    get_next: impl FnOnce(&DeviceState) -> Option<F>,
    call: impl FnOnce(F) -> vk::VkResult,
) -> vk::VkResult {
    if device.is_null() {
        return vk::VK_ERROR_INITIALIZATION_FAILED;
    }
    // SAFETY: Caller guarantees `device` is a valid non-null Vulkan dispatchable handle.
    let key = unsafe { dispatch_key(device) };
    let Some(state) = devices().read().get(&key).cloned() else {
        return vk::VK_ERROR_INITIALIZATION_FAILED;
    };
    if is_virtual_swapchain(&state, swapchain) {
        return vk::VK_SUCCESS;
    }
    match get_next(&state) {
        Some(f) => call(f),
        None => vk::VK_ERROR_INITIALIZATION_FAILED,
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn wait_for_present_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        present_id: u64,
        timeout: u64,
    ) -> vk::VkResult {
        // SAFETY: Forwarding valid Vulkan arguments to the next layer/ICD when not virtual.
        unsafe {
            forward_virtual_ok(
                device,
                swapchain,
                |s| s.wait_for_present_khr,
                |f| f(device, swapchain, present_id, timeout),
            )
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn wait_for_present2_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_present_wait2_info: *const c_void,
    ) -> vk::VkResult {
        // SAFETY: Forwarding valid Vulkan arguments to the next layer/ICD when not virtual.
        unsafe {
            forward_virtual_ok(
                device,
                swapchain,
                |s| s.wait_for_present2_khr,
                |f| f(device, swapchain, p_present_wait2_info),
            )
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn set_swapchain_present_timing_queue_size_ext(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        size: u32,
    ) -> vk::VkResult {
        // SAFETY: Forwarding valid Vulkan arguments to the next layer/ICD when not virtual.
        unsafe {
            forward_virtual_ok(
                device,
                swapchain,
                |s| s.set_swapchain_present_timing_queue_size_ext,
                |f| f(device, swapchain, size),
            )
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn get_swapchain_timing_properties_ext(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_timing_properties: *mut vk::VkSwapchainTimingPropertiesEXT,
        p_timing_properties_counter: *mut u64,
    ) -> vk::VkResult {
        // SAFETY: Caller supplies valid writable output pointers per the Vulkan ABI.
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_timing_properties.is_null() {
                    (*p_timing_properties).refresh_duration = 0;
                    (*p_timing_properties).refresh_interval = 0;
                }
                if !p_timing_properties_counter.is_null() {
                    *p_timing_properties_counter = 1;
                }
                return vk::VK_SUCCESS;
            }
            match state.get_swapchain_timing_properties_ext {
                Some(f) => f(
                    device,
                    swapchain,
                    p_timing_properties,
                    p_timing_properties_counter,
                ),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn get_swapchain_time_domain_properties_ext(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_time_domain_properties: *mut vk::VkSwapchainTimeDomainPropertiesEXT,
        p_time_domains_counter: *mut u64,
    ) -> vk::VkResult {
        // SAFETY: Caller supplies valid writable output pointers per the Vulkan ABI.
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_time_domain_properties.is_null() {
                    (*p_time_domain_properties).time_domain_count = 0;
                }
                if !p_time_domains_counter.is_null() {
                    *p_time_domains_counter = 1;
                }
                return vk::VK_SUCCESS;
            }
            match state.get_swapchain_time_domain_properties_ext {
                Some(f) => f(
                    device,
                    swapchain,
                    p_time_domain_properties,
                    p_time_domains_counter,
                ),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn get_past_presentation_timing_ext(
        device: vk::VkDevice,
        p_past_timing_info: *const vk::VkPastPresentationTimingInfoEXT,
        p_past_timing_properties: *mut vk::VkPastPresentationTimingPropertiesEXT,
    ) -> vk::VkResult {
        // SAFETY: Caller supplies valid input/output pointers per the Vulkan ABI.
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if !p_past_timing_info.is_null()
                && is_virtual_swapchain(&state, (*p_past_timing_info).swapchain)
            {
                if !p_past_timing_properties.is_null() {
                    (*p_past_timing_properties).timing_properties_counter = 1;
                    (*p_past_timing_properties).time_domains_counter = 1;
                    (*p_past_timing_properties).presentation_timing_count = 0;
                }
                return vk::VK_SUCCESS;
            }
            match state.get_past_presentation_timing_ext {
                Some(f) => f(device, p_past_timing_info, p_past_timing_properties),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

unsafe fn get_calibrated_timestamps_common(
    device: vk::VkDevice,
    timestamp_count: u32,
    p_timestamp_infos: *const vk::VkCalibratedTimestampInfoKHR,
    p_timestamps: *mut u64,
    p_max_deviation: *mut u64,
    is_khr: bool,
) -> vk::VkResult {
    // SAFETY: Caller forwards valid Vulkan pointers from the outer `extern "C"` entry point.
    unsafe {
        if device.is_null() {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        if state.has_virtual_swapchain.load(Ordering::Acquire)
            && !p_timestamp_infos.is_null()
            && timestamp_count > 0
        {
            let mut has_virtual = false;
            {
                let mut inner = None;
                for i in 0..timestamp_count as usize {
                    if let Some(sc) =
                        calibrated_timestamp_swapchain((*p_timestamp_infos.add(i)).p_next)
                    {
                        let guard = inner.get_or_insert_with(|| state.inner.lock());
                        if matches!(guard.swapchains.get(&sc), Some(SwapchainEntry::Virtual(_))) {
                            has_virtual = true;
                            break;
                        }
                    }
                }
            }
            if has_virtual {
                if !p_timestamps.is_null() {
                    for i in 0..timestamp_count as usize {
                        *p_timestamps.add(i) = 0;
                    }
                }
                if !p_max_deviation.is_null() {
                    *p_max_deviation = 1;
                }
                return vk::VK_SUCCESS;
            }
        }
        let next_fn = if is_khr {
            state.get_calibrated_timestamps_khr
        } else {
            state.get_calibrated_timestamps_ext
        };
        match next_fn {
            Some(f) => f(
                device,
                timestamp_count,
                p_timestamp_infos,
                p_timestamps,
                p_max_deviation,
            ),
            None => vk::VK_ERROR_INITIALIZATION_FAILED,
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn get_calibrated_timestamps_khr(
        device: vk::VkDevice,
        timestamp_count: u32,
        p_timestamp_infos: *const vk::VkCalibratedTimestampInfoKHR,
        p_timestamps: *mut u64,
        p_max_deviation: *mut u64,
    ) -> vk::VkResult {
        // SAFETY: Forwarding the Vulkan entry point arguments to `get_calibrated_timestamps_common`.
        unsafe {
            get_calibrated_timestamps_common(
                device,
                timestamp_count,
                p_timestamp_infos,
                p_timestamps,
                p_max_deviation,
                true,
            )
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn get_calibrated_timestamps_ext(
        device: vk::VkDevice,
        timestamp_count: u32,
        p_timestamp_infos: *const vk::VkCalibratedTimestampInfoKHR,
        p_timestamps: *mut u64,
        p_max_deviation: *mut u64,
    ) -> vk::VkResult {
        // SAFETY: Forwarding the Vulkan entry point arguments to `get_calibrated_timestamps_common`.
        unsafe {
            get_calibrated_timestamps_common(
                device,
                timestamp_count,
                p_timestamp_infos,
                p_timestamps,
                p_max_deviation,
                false,
            )
        }
    }
}

ffi_fn! {
    pub(in crate::linux) unsafe extern "C" fn set_hdr_metadata_ext(
        device: vk::VkDevice,
        swapchain_count: u32,
        p_swapchains: *const vk::VkSwapchainKHR,
        p_metadata: *const vk::VkHdrMetadataEXT,
    ) {
        // SAFETY: Caller supplies `swapchain_count` valid swapchain handles and matching metadata.
        unsafe {
            if device.is_null() || swapchain_count == 0 || p_swapchains.is_null() {
                return;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return;
            };
            let count = swapchain_count as usize;
            let mut real_scs: Option<Vec<vk::VkSwapchainKHR>> = None;
            let mut real_meta: Option<Vec<vk::VkHdrMetadataEXT>> = None;
            let mut saw_virtual = false;
            if state.has_virtual_swapchain.load(Ordering::Acquire) {
                let inner = state.inner.lock();
                for i in 0..count {
                    let sc = *p_swapchains.add(i);
                    let is_virtual =
                        matches!(inner.swapchains.get(&sc), Some(SwapchainEntry::Virtual(_)));
                    if is_virtual {
                        if !saw_virtual {
                            saw_virtual = true;
                            if i > 0 {
                                let mut scs = Vec::with_capacity(count - 1);
                                let mut meta = (!p_metadata.is_null())
                                    .then(|| Vec::with_capacity(count - 1));
                                for j in 0..i {
                                    scs.push(*p_swapchains.add(j));
                                    if let Some(m) = meta.as_mut() {
                                        m.push(*p_metadata.add(j));
                                    }
                                }
                                real_scs = Some(scs);
                                real_meta = meta;
                            }
                        }
                    } else if saw_virtual {
                        real_scs
                            .get_or_insert_with(|| Vec::with_capacity(count - i))
                            .push(sc);
                        if !p_metadata.is_null() {
                            real_meta
                                .get_or_insert_with(|| Vec::with_capacity(count - i))
                                .push(*p_metadata.add(i));
                        }
                    }
                }
            }
            let Some(f) = state.set_hdr_metadata_ext else {
                return;
            };
            if !saw_virtual {
                f(device, swapchain_count, p_swapchains, p_metadata);
                return;
            }
            if let Some(scs) = real_scs
                && !scs.is_empty()
            {
                let meta_ptr = real_meta.as_ref().map_or(ptr::null(), Vec::as_ptr);
                f(device, scs.len() as u32, scs.as_ptr(), meta_ptr);
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn set_latency_sleep_mode_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_sleep_mode_info: *const c_void,
    ) -> vk::VkResult {
        // SAFETY: Forwarding valid Vulkan arguments to the next layer/ICD when not virtual.
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                return vk::VK_SUCCESS;
            }
            match state.set_latency_sleep_mode_nv {
                Some(f) => f(device, swapchain, p_sleep_mode_info),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    pub(in crate::linux) unsafe extern "C" fn set_latency_marker_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_latency_marker_info: *const c_void,
    ) {
        // SAFETY: Forwarding valid Vulkan arguments to the next layer/ICD when not virtual.
        unsafe {
            if device.is_null() {
                return;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return;
            };
            if is_virtual_swapchain(&state, swapchain) {
                return;
            }
            if let Some(f) = state.set_latency_marker_nv {
                f(device, swapchain, p_latency_marker_info);
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn latency_sleep_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_sleep_info: *mut vk::VkLatencySleepInfoNV,
    ) -> vk::VkResult {
        // SAFETY: Caller supplies a valid `p_sleep_info` pointer when non-null.
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_sleep_info.is_null() {
                    let sleep_info = *p_sleep_info;
                    if sleep_info.signal_semaphore != 0
                        && let Some(signal_sem) = state.signal_semaphore
                    {
                        let sig = vk::VkSemaphoreSignalInfo {
                            s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
                            p_next: ptr::null(),
                            semaphore: sleep_info.signal_semaphore,
                            value: sleep_info.value,
                        };
                        return signal_sem(device, &sig);
                    }
                }
                return vk::VK_SUCCESS;
            }
            match state.latency_sleep_nv {
                Some(f) => f(device, swapchain, p_sleep_info),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    pub(in crate::linux) unsafe extern "C" fn get_latency_timings_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_latency_marker_info: *mut vk::VkGetLatencyMarkerInfoNV,
    ) {
        // SAFETY: Caller supplies a valid writable `p_latency_marker_info` pointer when non-null.
        unsafe {
            if device.is_null() {
                return;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_latency_marker_info.is_null() {
                    (*p_latency_marker_info).timing_count = 0;
                }
                return;
            }
            if let Some(f) = state.get_latency_timings_nv {
                f(device, swapchain, p_latency_marker_info);
            }
        }
    }
}
