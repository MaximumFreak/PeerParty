use super::*;
use crate::vk_ffi::{
    VK_ACCESS_MEMORY_WRITE_BIT, VK_ERROR_OUT_OF_DATE_KHR, VK_IMAGE_USAGE_SAMPLED_BIT,
    VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
    VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_SUBOPTIMAL_KHR, VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR,
    VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR,
};
use std::ptr;

#[test]
fn enabled_val_parses_kill_switch_values() {
    for on in [
        None,
        Some(""),
        Some("  "),
        Some("\t\n"),
        Some("1"),
        Some("true"),
        Some("TRUE"),
        Some("on"),
        Some("ON"),
        Some("yes"),
        Some("auto"),
        Some("falsehood"),
        Some("nope"),
    ] {
        assert!(
            is_virtual_swapchain_enabled_val(on),
            "expected true for {on:?}"
        );
    }
    for off in [
        "0", " 0 ", "false", "FALSE", "FaLsE", "off", "OfF", "\toff\n", "no", " no ", "NO", "No",
    ] {
        assert!(
            !is_virtual_swapchain_enabled_val(Some(off)),
            "expected false for {off:?}"
        );
    }
}

#[test]
fn format_pair_and_full_eligibility_cover_supported_and_rejected_cases() {
    assert_eq!(virtual_swapchain_format_pair(44), Some((87, 44)));
    assert_eq!(virtual_swapchain_format_pair(50), Some((87, 44)));
    assert_eq!(virtual_swapchain_format_pair(37), Some((28, 37)));
    assert_eq!(virtual_swapchain_format_pair(43), Some((28, 37)));
    assert_eq!(virtual_swapchain_format_pair(64), Some((24, 64)));
    assert_eq!(virtual_swapchain_format_pair(97), Some((10, 97)));
    for bad in [0u32, 4, 58, 100, 122, 9999] {
        assert_eq!(virtual_swapchain_format_pair(bad), None);
        assert!(!is_virtual_swapchain_format_supported(bad));
    }

    let base = VirtualSwapchainGeometry {
        width: 1280,
        height: 720,
        array_layers: 1,
        min_image_count: SLOTS as u32,
        image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        flags: 0,
        sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        has_queue_family_indices: false,
    };
    for fmt in [44u32, 50, 37, 43, 64, 97] {
        assert!(is_virtual_swapchain_eligible(fmt, base));
    }
    assert!(!is_virtual_swapchain_eligible(9999, base));
}

#[test]
fn geometry_eligibility_checks_bounds_flags_and_sharing() {
    let base = VirtualSwapchainGeometry {
        width: 1280,
        height: 720,
        array_layers: 1,
        min_image_count: SLOTS as u32,
        image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        flags: 0,
        sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        has_queue_family_indices: false,
    };
    assert!(is_virtual_swapchain_geometry_eligible(base));
    assert!(is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            width: MAX_VIRTUAL_SWAPCHAIN_DIMENSION,
            height: MAX_VIRTUAL_SWAPCHAIN_DIMENSION,
            flags: VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry { width: 0, ..base }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            height: MAX_VIRTUAL_SWAPCHAIN_DIMENSION + 1,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            array_layers: 2,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            min_image_count: 0,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            min_image_count: SLOTS as u32 + 1,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            image_usage: 0,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            flags: VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            flags: VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            sharing_mode: VK_SHARING_MODE_CONCURRENT,
            queue_family_index_count: 1,
            has_queue_family_indices: true,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            sharing_mode: VK_SHARING_MODE_CONCURRENT,
            queue_family_index_count: 2,
            has_queue_family_indices: false,
            ..base
        }
    ));
    assert!(is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            sharing_mode: VK_SHARING_MODE_CONCURRENT,
            queue_family_index_count: 2,
            has_queue_family_indices: true,
            ..base
        }
    ));
    assert!(!is_virtual_swapchain_geometry_eligible(
        VirtualSwapchainGeometry {
            sharing_mode: 2,
            ..base
        }
    ));
}

#[test]
fn virtual_image_usage_preserves_flags_and_optionally_adds_color_attachment() {
    assert_eq!(
        virtual_image_usage(VK_IMAGE_USAGE_TRANSFER_DST_BIT, false),
        VK_IMAGE_USAGE_TRANSFER_DST_BIT
    );
    assert_eq!(
        virtual_image_usage(VK_IMAGE_USAGE_TRANSFER_DST_BIT, true),
        VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
    );
    let full = VK_IMAGE_USAGE_TRANSFER_SRC_BIT
        | VK_IMAGE_USAGE_TRANSFER_DST_BIT
        | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
        | VK_IMAGE_USAGE_STORAGE_BIT;
    assert_eq!(virtual_image_usage(full, true), full);
    assert_eq!(virtual_image_usage(full, false), full);
}

#[test]
fn extract_virtual_image_params_handles_mutable_and_concurrent_caps() {
    let formats = [44u32, 50u32];
    let list = VkImageFormatListCreateInfo {
        s_type: VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
        p_next: ptr::null(),
        view_format_count: formats.len() as u32,
        p_view_formats: formats.as_ptr(),
    };
    let list_ptr = (&list as *const VkImageFormatListCreateInfo).cast::<c_void>();
    let qf = [0u32, 2u32, 3u32];

    // Non-mutable EXCLUSIVE ignores pNext format list and queue families.
    // SAFETY: Test passes valid stack-allocated `VkSwapchainCreateInfoKHR`.
    let p_excl = unsafe {
        extract_virtual_image_params(
            0,
            list_ptr,
            VK_SHARING_MODE_EXCLUSIVE,
            qf.len() as u32,
            qf.as_ptr(),
        )
    };
    assert_eq!(p_excl.image_flags, 0);
    assert!(p_excl.view_formats.is_empty());
    assert!(p_excl.queue_families.is_empty());
    assert!(!p_excl.is_concurrent);

    // Mutable CONCURRENT extracts both format list and queue families.
    // SAFETY: Test passes valid stack-allocated `VkSwapchainCreateInfoKHR` and queue slice.
    let p_conc = unsafe {
        extract_virtual_image_params(
            VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR,
            list_ptr,
            VK_SHARING_MODE_CONCURRENT,
            qf.len() as u32,
            qf.as_ptr(),
        )
    };
    assert_eq!(p_conc.image_flags, VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT);
    assert_eq!(p_conc.view_formats, vec![44, 50]);
    assert_eq!(p_conc.queue_families, vec![0, 2, 3]);
    assert!(p_conc.is_concurrent);

    // CONCURRENT with null pointer or oversized count is bounded safely.
    // SAFETY: Test exercises null pointer handling.
    let p_null = unsafe {
        extract_virtual_image_params(0, ptr::null(), VK_SHARING_MODE_CONCURRENT, 4, ptr::null())
    };
    assert!(p_null.is_concurrent);
    assert!(p_null.queue_families.is_empty());

    let many = [7u32; 24];
    // SAFETY: Test passes valid stack-allocated create info and queue slice.
    let p_cap = unsafe {
        extract_virtual_image_params(
            0,
            ptr::null(),
            VK_SHARING_MODE_CONCURRENT,
            many.len() as u32,
            many.as_ptr(),
        )
    };
    assert_eq!(p_cap.queue_families.len(), MAX_CONCURRENT_QUEUE_FAMILIES);
}

#[test]
fn present_barrier_masks_narrows_by_image_usage() {
    let base_stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_TRANSFER_BIT;
    let base_access = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_TRANSFER_WRITE_BIT;
    let storage_stage =
        base_stage | VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT;
    let storage_access = base_access | VK_ACCESS_SHADER_WRITE_BIT;

    assert_eq!(
        present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT),
        (base_stage, base_access)
    );
    assert_eq!(
        present_barrier_masks(
            VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT
                | VK_IMAGE_USAGE_SAMPLED_BIT
        ),
        (base_stage, base_access)
    );
    assert_eq!(
        present_barrier_masks(VK_IMAGE_USAGE_STORAGE_BIT),
        (storage_stage, storage_access)
    );
    assert_eq!(
        present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT),
        (storage_stage, storage_access)
    );
    assert_eq!(storage_stage & VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0);
    assert_eq!(storage_access & VK_ACCESS_MEMORY_WRITE_BIT, 0);
}

#[test]
fn present_release_queue_family_uses_ignored_for_concurrent() {
    assert_eq!(present_release_src_queue_family(false, 2), 2);
    assert_eq!(
        present_release_src_queue_family(true, 2),
        VK_QUEUE_FAMILY_IGNORED
    );
}

#[test]
fn present_release_barrier_populates_both_typed_and_raw_layouts() {
    let excl = PresentReleaseBarrier::new(
        0xABCD,
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT,
        false,
        3,
    );
    let (exp_stage, exp_access) =
        present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT);
    assert_eq!(excl.src_stage_mask, exp_stage);
    assert_eq!(excl.dst_stage_mask, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT);
    assert_eq!(excl.barrier.s_type, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER);
    assert!(excl.barrier.p_next.is_null());
    assert_eq!(excl.barrier.src_access_mask, exp_access);
    assert_eq!(excl.barrier.dst_access_mask, 0);
    assert_eq!(excl.barrier.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    assert_eq!(excl.barrier.new_layout, VK_IMAGE_LAYOUT_GENERAL);
    assert_eq!(excl.barrier.src_queue_family_index, 3);
    assert_eq!(
        excl.barrier.dst_queue_family_index,
        VK_QUEUE_FAMILY_EXTERNAL
    );
    assert_eq!(excl.barrier.image, 0xABCD);
    assert_eq!(
        excl.barrier.subresource_range.aspect_mask,
        VK_IMAGE_ASPECT_COLOR_BIT
    );

    let raw_b = excl.to_raw();
    assert_eq!(raw_b.s_type, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER);
    assert_eq!(raw_b.next, 0);
    assert_eq!(raw_b.src_access, exp_access);
    assert_eq!(raw_b.dst_access, 0);
    assert_eq!(raw_b.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    assert_eq!(raw_b.new_layout, VK_IMAGE_LAYOUT_GENERAL);
    assert_eq!(raw_b.src_family, 3);
    assert_eq!(raw_b.dst_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(raw_b.image, 0xABCD);
    assert_eq!(raw_b.aspect, VK_IMAGE_ASPECT_COLOR_BIT);
    assert_eq!(raw_b.mips, 1);
    assert_eq!(raw_b.layers, 1);

    let conc = PresentReleaseBarrier::new(0x1234, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, true, 3);
    assert_eq!(conc.barrier.src_queue_family_index, VK_QUEUE_FAMILY_IGNORED);
    assert_eq!(conc.to_raw().src_family, VK_QUEUE_FAMILY_IGNORED);
}

#[test]
fn present_wait_stages_handles_empty_inline_and_heap_counts() {
    let empty = PresentWaitStages::new(3, false, 0x1234);
    assert_eq!(empty.count(), 0);
    assert!(empty.as_slice().is_empty());
    assert!(empty.as_ptr().is_null());

    let zero = PresentWaitStages::new(0, true, 0x1234);
    assert_eq!(zero.count(), 0);
    assert!(zero.as_ptr().is_null());

    let small = PresentWaitStages::new(4, true, 0x5678);
    assert_eq!(small.count(), 4);
    assert_eq!(small.as_slice(), &[0x5678; 4]);
    assert!(!small.as_ptr().is_null());

    let large = PresentWaitStages::new(20, true, 0x9ABC);
    assert_eq!(large.count(), 20);
    assert_eq!(large.as_slice(), &[0x9ABC; 20]);
    assert!(!large.as_ptr().is_null());
}

#[test]
fn merge_present_result_enforces_vulkan_precedence() {
    assert_eq!(merge_present_result(VK_SUCCESS, VK_SUCCESS), VK_SUCCESS);
    assert_eq!(
        merge_present_result(VK_SUCCESS, VK_ERROR_OUT_OF_DATE_KHR),
        VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(
        merge_present_result(VK_ERROR_OUT_OF_DATE_KHR, VK_SUCCESS),
        VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(
        merge_present_result(VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR),
        VK_ERROR_INITIALIZATION_FAILED
    );
    assert_eq!(
        merge_present_result(VK_SUCCESS, VK_SUBOPTIMAL_KHR),
        VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        merge_present_result(VK_SUBOPTIMAL_KHR, VK_SUCCESS),
        VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        merge_present_result(VK_SUBOPTIMAL_KHR, VK_ERROR_OUT_OF_DATE_KHR),
        VK_ERROR_OUT_OF_DATE_KHR
    );
}

#[test]
fn extract_image_format_list_walks_pnext_chain() {
    // SAFETY: Test passes null or valid stack-allocated `pNext` chain.
    assert!(unsafe { extract_image_format_list(ptr::null()) }.is_empty());

    let formats = [44u32, 50u32];
    let list = VkImageFormatListCreateInfo {
        s_type: VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
        p_next: ptr::null(),
        view_format_count: formats.len() as u32,
        p_view_formats: formats.as_ptr(),
    };
    let head = VkBaseInStructure {
        s_type: 999,
        p_next: (&list as *const VkImageFormatListCreateInfo).cast::<VkBaseInStructure>(),
    };
    // SAFETY: Test constructs and inspects valid stack-allocated Vulkan `pNext` structs.
    let extracted =
        unsafe { extract_image_format_list((&head as *const VkBaseInStructure).cast::<c_void>()) };
    assert_eq!(extracted, vec![44, 50]);
}

#[test]
fn copy_swapchain_images_follows_vulkan_contract() {
    let imgs = [101u64, 202, 303];
    assert_eq!(
        // SAFETY: Test passes valid writable buffers or null for count query.
        unsafe { copy_swapchain_images(&imgs, ptr::null_mut(), ptr::null_mut()) },
        VK_ERROR_INITIALIZATION_FAILED
    );

    let mut count = 0u32;
    assert_eq!(
        // SAFETY: Test passes valid writable buffers or null for count query.
        unsafe { copy_swapchain_images(&imgs, &mut count, ptr::null_mut()) },
        VK_SUCCESS
    );
    assert_eq!(count, 3);

    let mut partial = [0u64; 2];
    let mut pcount = 2u32;
    assert_eq!(
        // SAFETY: Test passes valid writable buffers or null for count query.
        unsafe { copy_swapchain_images(&imgs, &mut pcount, partial.as_mut_ptr()) },
        VK_INCOMPLETE
    );
    assert_eq!(pcount, 2);
    assert_eq!(partial, [101, 202]);

    let mut full = [0u64; 4];
    let mut fcount = 4u32;
    assert_eq!(
        // SAFETY: Test passes valid writable buffers or null for count query.
        unsafe { copy_swapchain_images(&imgs, &mut fcount, full.as_mut_ptr()) },
        VK_SUCCESS
    );
    assert_eq!(fcount, 3);
    assert_eq!(&full[..3], &imgs);
}

#[test]
fn memory_type_selection_handles_device_local_readback_and_bounds() {
    let mut props = VkPhysicalDeviceMemoryProperties {
        memory_type_count: 4,
        ..Default::default()
    };
    // 0: host visible + coherent (uncached)
    props.memory_types[0].property_flags =
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    // 1: device local
    props.memory_types[1].property_flags = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
    // 2: host visible + cached (non-coherent)
    props.memory_types[2].property_flags =
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    // 3: host visible + coherent + cached
    props.memory_types[3].property_flags = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
        | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
        | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;

    // Device-local preferred over earlier compatible non-device-local type.
    assert_eq!(find_device_local_memory_type(&props, 0b0011), Some(1));
    // Falls back to non-device-local when no device-local bit is allowed.
    assert_eq!(find_device_local_memory_type(&props, 0b0001), Some(0));
    // Zero mask returns None.
    assert_eq!(find_device_local_memory_type(&props, 0), None);

    // Readback preference order: cached+coherent > cached > uncached coherent.
    assert_eq!(find_readback_memory_type(&props, 0b1111), Some((3, true)));
    assert_eq!(find_readback_memory_type(&props, 0b0101), Some((2, false)));
    assert_eq!(find_readback_memory_type(&props, 0b0001), Some((0, true)));
    assert_eq!(find_readback_memory_type(&props, 0b0010), None);

    // Oversized memory_type_count is clamped safely to VK_MAX_MEMORY_TYPES.
    props.memory_type_count = 99;
    assert_eq!(
        find_memory_type_with_flags(&props, 1 << 1, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
        Some(1)
    );
}

#[test]
fn full_image_copy_and_capture_barriers_match_linux_and_windows_modes() {
    let copy = full_image_copy_2d(1920, 1080);
    assert_eq!(copy.src_subresource.aspect_mask, VK_IMAGE_ASPECT_COLOR_BIT);
    assert_eq!(copy.src_subresource.mip_level, 0);
    assert_eq!(copy.src_subresource.base_array_layer, 0);
    assert_eq!(copy.src_subresource.layer_count, 1);
    assert_eq!(copy.dst_subresource.aspect_mask, VK_IMAGE_ASPECT_COLOR_BIT);
    assert_eq!(copy.extent.width, 1920);
    assert_eq!(copy.extent.height, 1080);
    assert_eq!(copy.extent.depth, 1);

    // Linux DMA-BUF mode: dst pre-barrier uses IGNORED, src preserves MEMORY_READ.
    let linux_bars = CaptureCopyBarriers::new(0x111, 0x222, 3, false, true);
    assert_eq!(linux_bars.before[0].image, 0x111);
    assert_eq!(
        linux_bars.before[0].src_access_mask,
        VK_ACCESS_MEMORY_READ_BIT
    );
    assert_eq!(
        linux_bars.before[0].dst_access_mask,
        VK_ACCESS_TRANSFER_READ_BIT
    );
    assert_eq!(
        linux_bars.before[0].old_layout,
        VK_IMAGE_LAYOUT_PRESENT_SRC_KHR
    );
    assert_eq!(
        linux_bars.before[0].new_layout,
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL
    );
    assert_eq!(linux_bars.before[1].image, 0x222);
    assert_eq!(
        linux_bars.before[1].src_queue_family_index,
        VK_QUEUE_FAMILY_IGNORED
    );
    assert_eq!(
        linux_bars.before[1].dst_queue_family_index,
        VK_QUEUE_FAMILY_IGNORED
    );
    assert_eq!(linux_bars.after[0].image, 0x222);
    assert_eq!(linux_bars.after[0].src_queue_family_index, 3);
    assert_eq!(
        linux_bars.after[0].dst_queue_family_index,
        VK_QUEUE_FAMILY_EXTERNAL
    );
    assert_eq!(linux_bars.after[0].new_layout, VK_IMAGE_LAYOUT_GENERAL);
    assert_eq!(
        linux_bars.after[1].dst_access_mask,
        VK_ACCESS_MEMORY_READ_BIT
    );

    // Windows D3D11 interop mode: dst pre-barrier acquires from EXTERNAL -> family,
    // and raw conversion matches every field.
    let win_bars = CaptureCopyBarriers::new(0x333, 0x444, 5, true, false);
    let (raw_before, raw_after) = win_bars.to_raw();
    assert_eq!(raw_before[0].image, 0x333);
    assert_eq!(raw_before[0].src_access, 0);
    assert_eq!(raw_before[1].image, 0x444);
    assert_eq!(raw_before[1].src_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(raw_before[1].dst_family, 5);
    assert_eq!(raw_after[0].image, 0x444);
    assert_eq!(raw_after[0].src_family, 5);
    assert_eq!(raw_after[0].dst_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(raw_after[1].image, 0x333);
    assert_eq!(raw_after[1].dst_access, 0);
}

#[test]
fn readback_copy_barriers_and_empty_signal_submit_helpers() {
    let rb = ReadbackCopyBarriers::new(0x5555);
    assert_eq!(rb.before.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    assert_eq!(rb.before.new_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    assert_eq!(rb.before.src_access_mask, 0);
    assert_eq!(rb.before.dst_access_mask, VK_ACCESS_TRANSFER_READ_BIT);
    assert_eq!(rb.before.src_queue_family_index, VK_QUEUE_FAMILY_IGNORED);
    assert_eq!(rb.before.dst_queue_family_index, VK_QUEUE_FAMILY_IGNORED);
    assert_eq!(rb.before.image, 0x5555);

    assert_eq!(rb.after.old_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    assert_eq!(rb.after.new_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    assert_eq!(rb.after.src_access_mask, VK_ACCESS_TRANSFER_READ_BIT);
    assert_eq!(rb.after.dst_access_mask, 0);
    assert_eq!(rb.after.image, 0x5555);

    let (raw_before, raw_after) = rb.to_raw();
    assert_eq!(raw_before.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    assert_eq!(raw_before.new_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    assert_eq!(raw_before.dst_access, VK_ACCESS_TRANSFER_READ_BIT);
    assert_eq!(raw_after.old_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    assert_eq!(raw_after.new_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    assert_eq!(raw_after.src_access, VK_ACCESS_TRANSFER_READ_BIT);

    let sem = 0xCAFEu64;
    let si = empty_signal_submit_info(&sem);
    assert_eq!(si.s_type, VK_STRUCTURE_TYPE_SUBMIT_INFO);
    assert_eq!(si.wait_semaphore_count, 0);
    assert_eq!(si.command_buffer_count, 0);
    assert_eq!(si.signal_semaphore_count, 1);
    assert_eq!(si.p_signal_semaphores, &sem as *const u64);

    let raw_si = empty_signal_raw_submit_info(&sem);
    assert_eq!(raw_si.s_type, VK_STRUCTURE_TYPE_SUBMIT_INFO);
    assert_eq!(raw_si.signal_count, 1);
    assert_eq!(raw_si.signals, &sem as *const u64);

    let zero = 0u64;
    let si_zero = empty_signal_submit_info(&zero);
    assert_eq!(si_zero.signal_semaphore_count, 0);
    assert!(si_zero.p_signal_semaphores.is_null());
    let raw_zero = empty_signal_raw_submit_info(&zero);
    assert_eq!(raw_zero.signal_count, 0);
    assert!(raw_zero.signals.is_null());
}

#[test]
fn present_wait_chain_handles_mixed_batches_and_failure_preservation() {
    assert!(PresentWaitChain::needs_signal_sem(0, 2, false));
    assert!(!PresentWaitChain::needs_signal_sem(1, 2, false));
    assert!(PresentWaitChain::needs_signal_sem(0, 1, true));
    assert!(PresentWaitChain::needs_signal_sem(1, 2, true));

    let orig = [10u64, 20u64];
    let mut chain = PresentWaitChain::new(2, orig.as_ptr());

    // Step 0 fails before consuming waits -> original waits remain intact for Step 1.
    let s0 = chain.begin_step();
    assert!(!s0.orig_consumed());
    assert_eq!(s0.waits(), (2, orig.as_ptr()));
    chain.finish_step(s0, false, None);

    // Step 1 consumes original waits and produces done_sem = 100.
    let s1 = chain.begin_step();
    assert!(!s1.orig_consumed());
    assert_eq!(s1.waits(), (2, orig.as_ptr()));
    chain.finish_step(s1, true, Some(100));

    // Step 2 receives carried sem 100, fails without consuming -> sem 100 is preserved!
    let s2 = chain.begin_step();
    assert!(s2.orig_consumed());
    let (cnt2, ptr2) = s2.waits();
    assert_eq!(cnt2, 1);
    // SAFETY: Test node stays alive through `PresentPNextSlice`.
    assert_eq!(unsafe { *ptr2 }, 100);
    chain.finish_step(s2, false, None);

    // Trailing real swapchain still receives carried sem 100.
    let s_real = chain.begin_step();
    assert!(s_real.orig_consumed());
    let (cnt_r, ptr_r) = s_real.waits();
    assert_eq!(cnt_r, 1);
    // SAFETY: Test node stays alive through `PresentPNextSlice`.
    assert_eq!(unsafe { *ptr_r }, 100);
    chain.finish_step(s_real, true, None);

    // After final step with next_sem = None, subsequent steps see (0, null).
    let s_empty = chain.begin_step();
    assert!(s_empty.orig_consumed());
    assert_eq!(s_empty.waits(), (0, ptr::null()));

    // Null original pointer yields (0, null) even when orig_wait_count > 0.
    let mut null_chain = PresentWaitChain::new(3, ptr::null());
    let sn = null_chain.begin_step();
    assert_eq!(sn.waits(), (0, ptr::null()));
}

#[test]
fn virtual_handle_allocator_and_old_swapchain_sanitization() {
    let alloc = VirtualHandleAllocator::new();
    assert_eq!(alloc.alloc(), VIRTUAL_SWAPCHAIN_HANDLE_BASE);
    assert_eq!(alloc.alloc(), VIRTUAL_SWAPCHAIN_HANDLE_BASE + 1);

    let mut next_id = 0u64;
    assert_eq!(
        next_virtual_swapchain_handle(&mut next_id),
        VIRTUAL_SWAPCHAIN_HANDLE_BASE
    );
    assert_eq!(next_id, VIRTUAL_SWAPCHAIN_HANDLE_BASE + 1);

    assert_eq!(sanitize_old_swapchain_handle(0x1234, true), 0);
    assert_eq!(sanitize_old_swapchain_handle(0x1234, false), 0x1234);
}

#[test]
fn extract_present_fence_reads_indexed_fence_and_skips_null() {
    let fences = [0x1111u64, 0u64, 0x3333u64];
    let fence_info = VkSwapchainPresentFenceInfoEXT {
        s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT,
        p_next: ptr::null(),
        swapchain_count: fences.len() as u32,
        p_fences: fences.as_ptr(),
    };
    let wrapper = VkBaseInStructure {
        s_type: 9999,
        p_next: (&fence_info as *const VkSwapchainPresentFenceInfoEXT).cast(),
    };
    let p_next = (&wrapper as *const VkBaseInStructure).cast::<c_void>();

    // SAFETY: Test constructs and inspects valid stack-allocated Vulkan `pNext` structs.
    unsafe {
        assert_eq!(extract_present_fence(ptr::null(), 0), None);
        assert_eq!(extract_present_fence(p_next, 0), Some(0x1111));
        assert_eq!(extract_present_fence(p_next, 1), None);
        assert_eq!(extract_present_fence(p_next, 2), Some(0x3333));
        assert_eq!(extract_present_fence(p_next, 3), None);
    }
}

#[test]
fn present_pnext_slice_passthrough_and_subset_filtering() {
    let unrelated = VkBaseInStructure {
        s_type: 12345,
        p_next: ptr::null(),
    };
    let unrelated_ptr = (&unrelated as *const VkBaseInStructure).cast::<c_void>();
    // SAFETY: Test constructs and inspects valid stack-allocated Vulkan `pNext` structs.
    unsafe {
        let empty = PresentPNextSlice::new(ptr::null(), &[0]);
        assert!(empty.as_ptr().is_null());

        let passthrough = PresentPNextSlice::new(unrelated_ptr, &[0]);
        assert_eq!(passthrough.as_ptr(), unrelated_ptr);
    }

    let fences = [0x10u64, 0x20, 0x30];
    let modes = [1u32, 2, 3];
    let ids = [100u64, 200, 300];
    let trailing_non_per_swapchain = VkBaseInStructure {
        s_type: 54321,
        p_next: ptr::null(),
    };
    let dev_group_stub = VkBaseInStructure {
        s_type: VK_STRUCTURE_TYPE_DEVICE_GROUP_PRESENT_INFO_KHR,
        p_next: (&trailing_non_per_swapchain as *const VkBaseInStructure).cast(),
    };
    let regions_stub = VkBaseInStructure {
        s_type: VK_STRUCTURE_TYPE_PRESENT_REGIONS_KHR,
        p_next: (&dev_group_stub as *const VkBaseInStructure).cast(),
    };
    let id_info = VkPresentIdKHR {
        s_type: VK_STRUCTURE_TYPE_PRESENT_ID_KHR,
        p_next: (&regions_stub as *const VkBaseInStructure).cast(),
        swapchain_count: 3,
        p_present_ids: ids.as_ptr(),
    };
    let mode_info = VkSwapchainPresentModeInfoEXT {
        s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT,
        p_next: (&id_info as *const VkPresentIdKHR).cast(),
        swapchain_count: 3,
        p_present_modes: modes.as_ptr(),
    };
    let fence_info = VkSwapchainPresentFenceInfoEXT {
        s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT,
        p_next: (&mode_info as *const VkSwapchainPresentModeInfoEXT).cast(),
        swapchain_count: 3,
        p_fences: fences.as_ptr(),
    };

    // SAFETY: Test constructs and inspects valid stack-allocated Vulkan `pNext` structs.
    unsafe {
        let sliced = PresentPNextSlice::new(
            (&fence_info as *const VkSwapchainPresentFenceInfoEXT).cast(),
            &[0, 2],
        );
        let mut seen_fence = false;
        let mut seen_mode = false;
        let mut seen_id = false;
        let mut seen_trailing = false;
        let mut cur = sliced.as_ptr().cast::<VkBaseInStructure>();
        while !cur.is_null() {
            match (*cur).s_type {
                VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT => {
                    let f = &*cur.cast::<VkSwapchainPresentFenceInfoEXT>();
                    assert_eq!(f.swapchain_count, 2);
                    assert_eq!(*f.p_fences.add(0), 0x10);
                    assert_eq!(*f.p_fences.add(1), 0x30);
                    seen_fence = true;
                }
                VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT => {
                    let m = &*cur.cast::<VkSwapchainPresentModeInfoEXT>();
                    assert_eq!(m.swapchain_count, 2);
                    assert_eq!(*m.p_present_modes.add(0), 1);
                    assert_eq!(*m.p_present_modes.add(1), 3);
                    seen_mode = true;
                }
                VK_STRUCTURE_TYPE_PRESENT_ID_KHR => {
                    let id = &*cur.cast::<VkPresentIdKHR>();
                    assert_eq!(id.swapchain_count, 2);
                    assert_eq!(*id.p_present_ids.add(0), 100);
                    assert_eq!(*id.p_present_ids.add(1), 300);
                    seen_id = true;
                }
                54321 => {
                    seen_trailing = true;
                }
                other => panic!("unexpected sType {other} in sliced pNext"),
            }
            cur = (*cur).p_next;
        }
        assert!(seen_fence && seen_mode && seen_id && seen_trailing);
    }
}

#[test]
fn virtual_swapchain_allows_present_wait2_and_present_timing_flags() {
    let geom = VirtualSwapchainGeometry {
        width: 1920,
        height: 1080,
        array_layers: 1,
        min_image_count: SLOTS as u32,
        image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        flags: VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR
            | VK_SWAPCHAIN_CREATE_PRESENT_ID_2_BIT_KHR
            | VK_SWAPCHAIN_CREATE_PRESENT_WAIT_2_BIT_KHR
            | VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT,
        sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        has_queue_family_indices: false,
    };
    assert!(is_virtual_swapchain_geometry_eligible(geom));

    let mut protected = geom;
    protected.flags |= crate::vk_ffi::VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR;
    assert!(!is_virtual_swapchain_geometry_eligible(protected));
}

#[test]
fn present_pnext_slice_drops_present_timings_info_ext() {
    let trailing = VkBaseInStructure {
        s_type: 99999,
        p_next: std::ptr::null(),
    };
    let timings = VkBaseInStructure {
        s_type: VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT,
        p_next: &raw const trailing,
    };
    // SAFETY: Test passes valid stack-allocated `pNext` chain.
    let slice = unsafe { PresentPNextSlice::new((&raw const timings).cast(), &[1]) };
    let head = slice.as_ptr().cast::<VkBaseInStructure>();
    assert!(!head.is_null());
    // SAFETY: Test constructs and inspects valid stack-allocated Vulkan `pNext` structs.
    unsafe {
        assert_eq!((*head).s_type, 99999);
        assert!((*head).p_next.is_null());
    }
}

#[test]
fn calibrated_timestamp_swapchain_extracts_handle() {
    let sc_info = VkSwapchainCalibratedTimestampInfoEXT {
        s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT,
        p_next: std::ptr::null(),
        swapchain: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
        present_stage: 1,
        time_domain_id: 42,
    };
    let outer = VkBaseInStructure {
        s_type: 12345,
        p_next: (&raw const sc_info).cast(),
    };
    assert_eq!(
        // SAFETY: Test passes null or valid stack-allocated `VkCalibratedTimestampInfoKHR` chain.
        unsafe { calibrated_timestamp_swapchain((&raw const outer).cast()) },
        Some(VIRTUAL_SWAPCHAIN_HANDLE_BASE)
    );
    assert_eq!(
        // SAFETY: Test passes null or valid stack-allocated `VkCalibratedTimestampInfoKHR` chain.
        unsafe { calibrated_timestamp_swapchain(std::ptr::null()) },
        None
    );
}
