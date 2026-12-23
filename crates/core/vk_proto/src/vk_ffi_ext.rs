//! External memory, DRM format modifier, and external fence/semaphore `#[repr(C)]` structs.

use std::ffi::{c_int, c_void};

use super::*;

/// `VkExternalMemoryImageCreateInfo`.
#[repr(C)]
pub struct VkExternalMemoryImageCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// External memory handle type bitmask.
    pub handle_types: VkFlags,
}

/// `VkExportMemoryAllocateInfo`.
#[repr(C)]
pub struct VkExportMemoryAllocateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Exportable external memory handle types.
    pub handle_types: VkFlags,
}

/// `VkMemoryDedicatedAllocateInfo`.
#[repr(C)]
pub struct VkMemoryDedicatedAllocateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Dedicated image handle (or `0`).
    pub image: VkImage,
    /// Dedicated buffer handle (or `0`).
    pub buffer: u64,
}

/// `VkMemoryGetFdInfoKHR`.
#[repr(C)]
pub struct VkMemoryGetFdInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Memory allocation handle.
    pub memory: VkDeviceMemory,
    /// External memory handle type to export.
    pub handle_type: VkFlags,
}

/// `VkPhysicalDeviceProperties2`.
#[repr(C)]
pub struct VkPhysicalDeviceProperties2 {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Oversized 8-byte-aligned buffer covering `VkPhysicalDeviceProperties` (824 bytes on x86_64).
    pub properties_raw: [u64; 128],
}

/// `VkPhysicalDeviceIDProperties`.
#[repr(C)]
pub struct VkPhysicalDeviceIDProperties {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Globally unique physical device identifier.
    pub device_uuid: [u8; 16],
    /// Globally unique driver identifier.
    pub driver_uuid: [u8; 16],
    /// Locally unique device identifier (Windows).
    pub device_luid: [u8; 8],
    /// Node mask identifying the adapter within a linked group.
    pub device_node_mask: u32,
    /// Non-zero if `device_luid` is valid.
    pub device_luid_valid: VkBool32,
}

/// `VkFormatProperties`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkFormatProperties {
    /// Linear tiling feature bitmask.
    pub linear_tiling_features: VkFlags,
    /// Optimal tiling feature bitmask.
    pub optimal_tiling_features: VkFlags,
    /// Buffer feature bitmask.
    pub buffer_features: VkFlags,
}

/// `VkFormatProperties2`.
#[repr(C)]
pub struct VkFormatProperties2 {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Queried format properties.
    pub format_properties: VkFormatProperties,
}

/// `VkDrmFormatModifierPropertiesEXT`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkDrmFormatModifierPropertiesEXT {
    /// DRM format modifier value.
    pub drm_format_modifier: u64,
    /// Number of memory planes required by this modifier.
    pub drm_format_modifier_plane_count: u32,
    /// Supported format feature bitmask.
    pub drm_format_modifier_tiling_features: VkFlags,
}

/// `VkDrmFormatModifierPropertiesListEXT`.
#[repr(C)]
pub struct VkDrmFormatModifierPropertiesListEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Number of modifier entries.
    pub drm_format_modifier_count: u32,
    /// Output modifier properties array.
    pub p_drm_format_modifier_properties: *mut VkDrmFormatModifierPropertiesEXT,
}

/// `VkPhysicalDeviceImageFormatInfo2`.
#[repr(C)]
pub struct VkPhysicalDeviceImageFormatInfo2 {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Image pixel format.
    pub format: VkFormat,
    /// Image type (`VkImageType`).
    pub image_type: u32,
    /// Image tiling mode.
    pub tiling: u32,
    /// Image usage flags.
    pub usage: VkFlags,
    /// Image creation flags.
    pub flags: VkFlags,
}

/// `VkPhysicalDeviceExternalImageFormatInfo`.
#[repr(C)]
pub struct VkPhysicalDeviceExternalImageFormatInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// External memory handle type.
    pub handle_type: VkFlags,
}

/// `VkPhysicalDeviceImageDrmFormatModifierInfoEXT`.
#[repr(C)]
pub struct VkPhysicalDeviceImageDrmFormatModifierInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// DRM format modifier to query.
    pub drm_format_modifier: u64,
    /// Image sharing mode.
    pub sharing_mode: u32,
    /// Number of concurrent queue family indices.
    pub queue_family_index_count: u32,
    /// Concurrent queue family index array.
    pub p_queue_family_indices: *const u32,
}

/// `VkImageFormatProperties`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageFormatProperties {
    /// Maximum supported image extent.
    pub max_extent: VkExtent3D,
    /// Maximum supported mip levels.
    pub max_mip_levels: u32,
    /// Maximum supported array layers.
    pub max_array_layers: u32,
    /// Supported sample count bitmask.
    pub sample_counts: VkFlags,
    /// Maximum total image size in bytes.
    pub max_resource_size: VkDeviceSize,
}

/// `VkImageFormatProperties2`.
#[repr(C)]
pub struct VkImageFormatProperties2 {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Queried image format properties.
    pub image_format_properties: VkImageFormatProperties,
}

/// `VkExternalMemoryProperties`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkExternalMemoryProperties {
    /// External memory capability flags.
    pub external_memory_features: VkFlags,
    /// Handle types exportable from an imported allocation.
    pub export_from_imported_handle_types: VkFlags,
    /// Compatible external memory handle types.
    pub compatible_handle_types: VkFlags,
}

/// `VkExternalImageFormatProperties`.
#[repr(C)]
pub struct VkExternalImageFormatProperties {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Queried external memory properties.
    pub external_memory_properties: VkExternalMemoryProperties,
}

/// `VkImageDrmFormatModifierListCreateInfoEXT`.
#[repr(C)]
pub struct VkImageDrmFormatModifierListCreateInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of candidate modifiers.
    pub drm_format_modifier_count: u32,
    /// Candidate DRM format modifier array.
    pub p_drm_format_modifiers: *const u64,
}

/// `VkImageDrmFormatModifierPropertiesEXT`.
#[repr(C)]
pub struct VkImageDrmFormatModifierPropertiesEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Selected DRM format modifier.
    pub drm_format_modifier: u64,
}

/// `VkPhysicalDeviceExternalSemaphoreInfo`.
#[repr(C)]
pub struct VkPhysicalDeviceExternalSemaphoreInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// External semaphore handle type to query.
    pub handle_type: VkFlags,
}

/// `VkExternalSemaphoreProperties`.
#[repr(C)]
pub struct VkExternalSemaphoreProperties {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Handle types exportable from an imported semaphore.
    pub export_from_imported_handle_types: VkFlags,
    /// Compatible external semaphore handle types.
    pub compatible_handle_types: VkFlags,
    /// External semaphore feature flags.
    pub external_semaphore_features: VkFlags,
}

/// `VkExportSemaphoreCreateInfo`.
#[repr(C)]
pub struct VkExportSemaphoreCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Exportable external semaphore handle types.
    pub handle_types: VkFlags,
}

/// `VkSemaphoreGetFdInfoKHR`.
#[repr(C)]
pub struct VkSemaphoreGetFdInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Semaphore handle to export.
    pub semaphore: VkSemaphore,
    /// External semaphore handle type.
    pub handle_type: VkFlags,
}

/// `VkPhysicalDeviceMemoryProperties2`.
#[repr(C)]
pub struct VkPhysicalDeviceMemoryProperties2 {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Core memory type and heap properties.
    pub memory_properties: VkPhysicalDeviceMemoryProperties,
}

/// `VkPhysicalDeviceMemoryBudgetPropertiesEXT`.
#[repr(C)]
pub struct VkPhysicalDeviceMemoryBudgetPropertiesEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Per-heap budget estimate in bytes.
    pub heap_budget: [VkDeviceSize; VK_MAX_MEMORY_HEAPS],
    /// Per-heap current usage estimate in bytes.
    pub heap_usage: [VkDeviceSize; VK_MAX_MEMORY_HEAPS],
}

/// `VkImageDrmFormatModifierExplicitCreateInfoEXT`.
#[repr(C)]
pub struct VkImageDrmFormatModifierExplicitCreateInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Explicit DRM format modifier.
    pub drm_format_modifier: u64,
    /// Number of plane layouts.
    pub drm_format_modifier_plane_count: u32,
    /// Plane layout array.
    pub p_plane_layouts: *const VkSubresourceLayout,
}

/// `VkMemoryFdPropertiesKHR`.
#[repr(C)]
pub struct VkMemoryFdPropertiesKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Compatible memory type bitmask.
    pub memory_type_bits: u32,
}

/// `VkImportMemoryFdInfoKHR`.
#[repr(C)]
pub struct VkImportMemoryFdInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// External memory handle type.
    pub handle_type: VkFlags,
    /// File descriptor to import.
    pub fd: c_int,
}

/// `VkImportSemaphoreFdInfoKHR`.
#[repr(C)]
pub struct VkImportSemaphoreFdInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Target semaphore handle.
    pub semaphore: VkSemaphore,
    /// Import flags (e.g. `VK_SEMAPHORE_IMPORT_TEMPORARY_BIT`).
    pub flags: VkFlags,
    /// External semaphore handle type.
    pub handle_type: VkFlags,
    /// File descriptor to import.
    pub fd: c_int,
}

/// `VkExportFenceCreateInfo`.
#[repr(C)]
pub struct VkExportFenceCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Exportable external fence handle types.
    pub handle_types: VkFlags,
}

/// `VkFenceGetFdInfoKHR`.
#[repr(C)]
pub struct VkFenceGetFdInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Fence handle to export.
    pub fence: VkFence,
    /// External fence handle type.
    pub handle_type: VkFlags,
}
