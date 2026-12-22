use super::*;
use std::mem::{offset_of, size_of};

#[test]
fn vulkan_structure_types_and_constants_match_spec() {
    assert_eq!(VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, 3);
    assert_eq!(VK_STRUCTURE_TYPE_SUBMIT_INFO, 4);
    assert_eq!(VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 5);
    assert_eq!(VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, 8);
    assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, 9);
    assert_eq!(VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, 14);
    assert_eq!(VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, 39);
    assert_eq!(VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 40);
    assert_eq!(VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, 42);
    assert_eq!(VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, 45);
    assert_eq!(VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR, 1000001000);
    assert_eq!(VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, 1000001001);
    assert_eq!(VK_STRUCTURE_TYPE_ACQUIRE_NEXT_IMAGE_INFO_KHR, 1000060010);
    assert_eq!(VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, 1000147000);
    assert_eq!(
        VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
        1_000_207_003
    );
    assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO, 1_000_207_004);
    assert_eq!(VK_TIMEOUT, 2);
    assert_eq!(VK_INCOMPLETE, 5);
    assert_eq!(VK_ERROR_OUT_OF_DATE_KHR, -1000001004);
    assert_eq!(
        VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
        1000072001
    );
    assert_eq!(VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO, 1000072002);
    assert_eq!(VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR, 1000074002);
    assert_eq!(
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,
        1000076000
    );
    assert_eq!(VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES, 1000076001);
    assert_eq!(VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO, 1000077000);
    assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR, 1000079001);
    assert_eq!(VK_STRUCTURE_TYPE_EXPORT_FENCE_CREATE_INFO, 1000113000);
    assert_eq!(VK_STRUCTURE_TYPE_FENCE_GET_FD_INFO_KHR, 1000115001);
    assert_eq!(VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, 1000127001);
    assert_eq!(
        VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
        1000158003
    );
    assert_eq!(
        VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
        1000158005
    );
    assert_eq!(VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT, 0x0000_0200);
    assert_eq!(VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT, 0x0000_0001);
    assert_eq!(VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT, 0x0000_0010);
    assert_eq!(VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT, 0x0000_0001);
    assert_eq!(VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT, 0x0000_0008);
    assert_eq!(VK_IMAGE_TILING_LINEAR, 1);
    assert_eq!(VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT, 1000158000);
    assert_eq!(VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT, 0x0000_0080);
    assert_eq!(VK_QUEUE_FAMILY_EXTERNAL, 0xFFFF_FFFE);
}

#[test]
fn vulkan_struct_layouts_match_c_abi() {
    assert_eq!(size_of::<VkExtensionProperties>(), 260);
    assert_eq!(size_of::<VkPhysicalDeviceMemoryProperties>(), 520);
    assert_eq!(size_of::<VkMemoryRequirements>(), 24);
    assert_eq!(size_of::<VkSubresourceLayout>(), 40);
    assert_eq!(size_of::<VkImageCopy>(), 68);
    assert_eq!(
        offset_of!(VkExternalMemoryImageCreateInfo, handle_types),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkExportMemoryAllocateInfo, handle_types),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkMemoryDedicatedAllocateInfo, image),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkMemoryGetFdInfoKHR, memory),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkPhysicalDeviceExternalSemaphoreInfo, handle_type),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(
            VkExternalSemaphoreProperties,
            export_from_imported_handle_types
        ),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkExternalSemaphoreProperties, external_semaphore_features),
        size_of::<usize>() * 2 + 8
    );
    assert_eq!(
        offset_of!(VkExportSemaphoreCreateInfo, handle_types),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkSemaphoreGetFdInfoKHR, semaphore),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkExportFenceCreateInfo, handle_types),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkFenceGetFdInfoKHR, fence),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkImageDrmFormatModifierPropertiesEXT, drm_format_modifier),
        size_of::<usize>() * 2
    );
    assert_eq!(size_of::<VkDrmFormatModifierPropertiesEXT>(), 16);
    assert_eq!(
        offset_of!(VkPhysicalDeviceIDProperties, device_uuid),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkPhysicalDeviceIDProperties, driver_uuid),
        size_of::<usize>() * 2 + 16
    );
    assert_eq!(
        offset_of!(
            VkDrmFormatModifierPropertiesListEXT,
            p_drm_format_modifier_properties
        ),
        size_of::<usize>() * 3
    );
    assert_eq!(
        offset_of!(
            VkPhysicalDeviceImageDrmFormatModifierInfoEXT,
            drm_format_modifier
        ),
        size_of::<usize>() * 2
    );
    assert_eq!(size_of::<VkImageFormatProperties>(), 32);
    assert_eq!(size_of::<VkExternalMemoryProperties>(), 12);
    assert_eq!(
        offset_of!(VkAcquireNextImageInfoKHR, swapchain),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkAcquireNextImageInfoKHR, device_mask),
        size_of::<usize>() * 2 + 32
    );
    assert_eq!(
        offset_of!(VkImageFormatListCreateInfo, view_format_count),
        size_of::<usize>() * 2
    );
    assert_eq!(
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
        1_000_059_006
    );
    assert_eq!(
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
        1_000_237_000
    );
    assert_eq!(
        offset_of!(VkPhysicalDeviceMemoryProperties2, memory_properties),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkPhysicalDeviceMemoryBudgetPropertiesEXT, heap_budget),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkPhysicalDeviceMemoryBudgetPropertiesEXT, heap_usage),
        size_of::<usize>() * 2 + size_of::<VkDeviceSize>() * VK_MAX_MEMORY_HEAPS
    );
    assert_eq!(
        offset_of!(
            VkImageDrmFormatModifierExplicitCreateInfoEXT,
            drm_format_modifier
        ),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkMemoryFdPropertiesKHR, memory_type_bits),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkImportMemoryFdInfoKHR, handle_type),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkImportMemoryFdInfoKHR, fd),
        size_of::<usize>() * 2 + 4
    );
    assert_eq!(
        offset_of!(VkImportSemaphoreFdInfoKHR, semaphore),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(VkImportSemaphoreFdInfoKHR, fd),
        size_of::<usize>() * 2 + 16
    );
}

#[test]
fn raw_structs_match_canonical_vk_sizes() {
    assert_eq!(size_of::<raw::AppInfo>(), size_of::<VkApplicationInfo>());
    assert_eq!(
        size_of::<raw::InstanceInfo>(),
        size_of::<VkInstanceCreateInfo>()
    );
    assert_eq!(
        size_of::<raw::QueueInfo>(),
        size_of::<VkDeviceQueueCreateInfo>()
    );
    assert_eq!(
        size_of::<raw::DeviceInfo>(),
        size_of::<VkDeviceCreateInfo>()
    );
    assert_eq!(
        size_of::<raw::QueueInfo2>(),
        size_of::<VkDeviceQueueInfo2>()
    );
    assert_eq!(
        size_of::<raw::SwapchainInfo>(),
        size_of::<VkSwapchainCreateInfoKHR>()
    );
    assert_eq!(size_of::<raw::PresentInfo>(), size_of::<VkPresentInfoKHR>());
    assert_eq!(
        size_of::<raw::AcquireNextImageInfo>(),
        size_of::<VkAcquireNextImageInfoKHR>()
    );
    assert_eq!(
        size_of::<raw::ImageFormatListInfo>(),
        size_of::<VkImageFormatListCreateInfo>()
    );
    assert_eq!(
        size_of::<raw::BeginInfo>(),
        size_of::<VkCommandBufferBeginInfo>()
    );
    assert_eq!(
        size_of::<raw::ImageBarrier>(),
        size_of::<VkImageMemoryBarrier>()
    );
    assert_eq!(size_of::<raw::SubmitInfo>(), size_of::<VkSubmitInfo>());
    assert_eq!(size_of::<raw::ImageInfo>(), size_of::<VkImageCreateInfo>());
    assert_eq!(
        size_of::<raw::MemAlloc>(),
        size_of::<VkMemoryAllocateInfo>()
    );
    assert_eq!(
        size_of::<raw::AllocInfo>(),
        size_of::<VkCommandBufferAllocateInfo>()
    );
    assert_eq!(size_of::<raw::BufferImageCopy>(), 56);
    assert_eq!(offset_of!(raw::SetLayoutBinding, samplers), 16);
    assert_eq!(offset_of!(raw::WriteSet, set), size_of::<usize>() * 2);
    assert_eq!(offset_of!(raw::PassBegin, pass), size_of::<usize>() * 2);
    assert_eq!(
        size_of::<raw::ExternalImage>(),
        size_of::<VkExternalMemoryImageCreateInfo>()
    );
    assert_eq!(
        size_of::<raw::DedicatedAlloc>(),
        size_of::<VkMemoryDedicatedAllocateInfo>()
    );
    assert_eq!(
        offset_of!(raw::TimelineSemaphoreFeatures, timeline_semaphore),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(raw::SemaphoreWaitInfo, flags),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(raw::SemaphoreTypeInfo, semaphore_type),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(raw::ImportSemaphoreWin32, semaphore),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(raw::TimelineSubmitInfo, wait_count),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(raw::BufferBarrier, buffer),
        size_of::<usize>() * 2 + 16
    );
    assert_eq!(
        offset_of!(raw::MappedMemoryRange, memory),
        size_of::<usize>() * 2
    );
    assert_eq!(offset_of!(raw::Win32Props, bits), size_of::<usize>() * 2);
    assert_eq!(
        offset_of!(raw::ImportWin32Memory, handle_type),
        size_of::<usize>() * 2
    );
    assert_eq!(VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, 6);
    assert_eq!(VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER, 44);
    assert_eq!(VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, 51);
    assert_eq!(
        VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR,
        1_000_073_000
    );
    assert_eq!(
        VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR,
        1_000_073_001
    );
    assert_eq!(
        VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR,
        1_000_078_000
    );
    assert_eq!(
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
        1_000_207_000
    );
    assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, 1_000_207_002);
    assert_eq!(VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT, 0x8);
    assert_eq!(VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT, 0x8);
    assert_eq!(VK_SEMAPHORE_TYPE_TIMELINE, 1);
}
