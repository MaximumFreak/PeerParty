use std::ffi::c_char;
use std::ptr;
use std::time::Duration;

use crate::virtual_swapchain::VIRTUAL_SWAPCHAIN_HANDLE_BASE;

use super::swapchain::*;
use super::*;
use std::ffi::c_int;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::dmabuf::{DmabufMsg, DmabufRelease, DmabufSurfaceReject};

use crate::ipc::send_msg_with_fds;

static NEXT_PRESENT_CALLS: AtomicUsize = AtomicUsize::new(0);
static NEXT_DESTROY_CALLS: AtomicUsize = AtomicUsize::new(0);
static NEXT_CREATE_OLD_SC: AtomicUsize = AtomicUsize::new(usize::MAX);
static COPY_IMAGE_CALLS: AtomicUsize = AtomicUsize::new(0);
static SUBMIT_CALLS: AtomicUsize = AtomicUsize::new(0);
static MOCK_HANDLE_SEQ: AtomicUsize = AtomicUsize::new(500);

unsafe extern "C" fn mock_gdpa(_: vk::VkDevice, _: *const c_char) -> vk::PfnVkVoidFunction {
    None
}
unsafe extern "C" fn mock_next_create(
    _: vk::VkDevice,
    info: *const vk::VkSwapchainCreateInfoKHR,
    _: *const c_void,
    out: *mut vk::VkSwapchainKHR,
) -> vk::VkResult {
    NEXT_CREATE_OLD_SC.store(unsafe { (*info).old_swapchain } as usize, Ordering::SeqCst);
    unsafe { *out = 0x9999 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_next_destroy(_: vk::VkDevice, _: vk::VkSwapchainKHR, _: *const c_void) {
    NEXT_DESTROY_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn mock_next_present(
    _: vk::VkQueue,
    _: *const vk::VkPresentInfoKHR,
) -> vk::VkResult {
    NEXT_PRESENT_CALLS.fetch_add(1, Ordering::SeqCst);
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_create_image(
    _: vk::VkDevice,
    _: *const vk::VkImageCreateInfo,
    _: *const c_void,
    out: *mut vk::VkImage,
) -> vk::VkResult {
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_image(_: vk::VkDevice, _: vk::VkImage, _: *const c_void) {}
unsafe extern "C" fn mock_get_reqs(
    _: vk::VkDevice,
    _: vk::VkImage,
    out: *mut vk::VkMemoryRequirements,
) {
    unsafe {
        *out = vk::VkMemoryRequirements {
            size: 4096,
            alignment: 64,
            memory_type_bits: 1,
        };
    }
}
unsafe extern "C" fn mock_get_layout(
    _: vk::VkDevice,
    _: vk::VkImage,
    _: *const vk::VkImageSubresource,
    out: *mut vk::VkSubresourceLayout,
) {
    unsafe {
        *out = vk::VkSubresourceLayout {
            offset: 0,
            size: 1280 * 720 * 4,
            row_pitch: 1280 * 4,
            array_pitch: 0,
            depth_pitch: 0,
        };
    }
}
unsafe extern "C" fn mock_alloc_mem(
    _: vk::VkDevice,
    _: *const vk::VkMemoryAllocateInfo,
    _: *const c_void,
    out: *mut vk::VkDeviceMemory,
) -> vk::VkResult {
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_free_mem(_: vk::VkDevice, _: vk::VkDeviceMemory, _: *const c_void) {}
unsafe extern "C" fn mock_bind_mem(
    _: vk::VkDevice,
    _: vk::VkImage,
    _: vk::VkDeviceMemory,
    _: vk::VkDeviceSize,
) -> vk::VkResult {
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_get_mem_fd(
    _: vk::VkDevice,
    _: *const vk::VkMemoryGetFdInfoKHR,
    out: *mut c_int,
) -> vk::VkResult {
    let mut fds = [-1 as c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return vk::VK_ERROR_INITIALIZATION_FAILED;
    }
    unsafe {
        libc::close(fds[1]);
        *out = fds[0];
    }
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_create_pool(
    _: vk::VkDevice,
    _: *const vk::VkCommandPoolCreateInfo,
    _: *const c_void,
    out: *mut vk::VkCommandPool,
) -> vk::VkResult {
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_pool(_: vk::VkDevice, _: vk::VkCommandPool, _: *const c_void) {}
unsafe extern "C" fn mock_alloc_cmds(
    _: vk::VkDevice,
    info: *const vk::VkCommandBufferAllocateInfo,
    out: *mut vk::VkCommandBuffer,
) -> vk::VkResult {
    let count = unsafe { (*info).command_buffer_count } as usize;
    for i in 0..count {
        unsafe {
            *out.add(i) = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as vk::VkCommandBuffer;
        }
    }
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_reset_cmd(_: vk::VkCommandBuffer, _: vk::VkFlags) -> vk::VkResult {
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_begin_cmd(
    _: vk::VkCommandBuffer,
    _: *const vk::VkCommandBufferBeginInfo,
) -> vk::VkResult {
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_end_cmd(_: vk::VkCommandBuffer) -> vk::VkResult {
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_barrier(
    _: vk::VkCommandBuffer,
    _: vk::VkFlags,
    _: vk::VkFlags,
    _: vk::VkFlags,
    _: u32,
    _: *const c_void,
    _: u32,
    _: *const c_void,
    _: u32,
    _: *const vk::VkImageMemoryBarrier,
) {
}
unsafe extern "C" fn mock_copy_image(
    _: vk::VkCommandBuffer,
    _: vk::VkImage,
    _: u32,
    _: vk::VkImage,
    _: u32,
    _: u32,
    _: *const vk::VkImageCopy,
) {
    COPY_IMAGE_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn mock_queue_submit(
    _: vk::VkQueue,
    _: u32,
    _: *const vk::VkSubmitInfo,
    _: vk::VkFence,
) -> vk::VkResult {
    SUBMIT_CALLS.fetch_add(1, Ordering::SeqCst);
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_create_fence(
    _: vk::VkDevice,
    _: *const vk::VkFenceCreateInfo,
    _: *const c_void,
    out: *mut vk::VkFence,
) -> vk::VkResult {
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_fence(_: vk::VkDevice, _: vk::VkFence, _: *const c_void) {}
unsafe extern "C" fn mock_reset_fences(
    _: vk::VkDevice,
    _: u32,
    _: *const vk::VkFence,
) -> vk::VkResult {
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_get_fence_status(_: vk::VkDevice, _: vk::VkFence) -> vk::VkResult {
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_get_fence_fd(
    _: vk::VkDevice,
    _: *const vk::VkFenceGetFdInfoKHR,
    out: *mut c_int,
) -> vk::VkResult {
    unsafe { *out = -1 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_create_sem(
    _: vk::VkDevice,
    _: *const vk::VkSemaphoreCreateInfo,
    _: *const c_void,
    out: *mut vk::VkSemaphore,
) -> vk::VkResult {
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_sem(_: vk::VkDevice, _: vk::VkSemaphore, _: *const c_void) {}
unsafe extern "C" fn mock_device_wait_idle(_: vk::VkDevice) -> vk::VkResult {
    vk::VK_SUCCESS
}

fn mock_capture_funcs() -> CaptureFuncs {
    CaptureFuncs {
        create_image: mock_create_image,
        destroy_image: mock_destroy_image,
        get_image_memory_requirements: mock_get_reqs,
        get_image_subresource_layout: mock_get_layout,
        get_image_drm_format_modifier_properties: None,
        allocate_memory: mock_alloc_mem,
        free_memory: mock_free_mem,
        bind_image_memory: mock_bind_mem,
        get_memory_fd: mock_get_mem_fd,
        create_command_pool: mock_create_pool,
        destroy_command_pool: mock_destroy_pool,
        allocate_command_buffers: mock_alloc_cmds,
        reset_command_buffer: mock_reset_cmd,
        begin_command_buffer: mock_begin_cmd,
        end_command_buffer: mock_end_cmd,
        cmd_pipeline_barrier: mock_barrier,
        cmd_copy_image: mock_copy_image,
        queue_submit: mock_queue_submit,
        create_fence: mock_create_fence,
        destroy_fence: mock_destroy_fence,
        reset_fences: mock_reset_fences,
        get_fence_status: mock_get_fence_status,
        get_fence_fd: Some(mock_get_fence_fd),
        create_semaphore: mock_create_sem,
        destroy_semaphore: mock_destroy_sem,
        device_wait_idle: mock_device_wait_idle,
    }
}

#[test]
fn sanitize_old_swapchain_strips_only_virtual_handles() {
    let mut info = vk::VkSwapchainCreateInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        p_next: ptr::null(),
        flags: 0,
        surface: 1,
        min_image_count: 3,
        image_format: 44,
        image_color_space: 0,
        image_extent: vk::VkExtent2D {
            width: 640,
            height: 480,
        },
        image_array_layers: 1,
        image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        p_queue_family_indices: ptr::null(),
        pre_transform: 0,
        composite_alpha: 0,
        present_mode: 0,
        clipped: vk::VK_TRUE,
        old_swapchain: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
    };
    assert_eq!(sanitize_old_swapchain(info, true).old_swapchain, 0);
    info.old_swapchain = 0x1234;
    assert_eq!(sanitize_old_swapchain(info, false).old_swapchain, 0x1234);
}

#[test]
fn virtual_swapchain_end_to_end_acquire_present_timeout_and_fallback() {
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");

    // Fake dispatchable handles: first word is the shared dispatch key.
    let dispatch_key_val: usize = 0xDEAD_BEEF_1234_5678;
    let mut fake_dev_obj: usize = dispatch_key_val;
    let mut fake_queue_obj: usize = dispatch_key_val;
    let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
    let fake_queue = (&mut fake_queue_obj as *mut usize).cast::<c_void>();

    let mut mem_props = vk::VkPhysicalDeviceMemoryProperties {
        memory_type_count: 1,
        ..Default::default()
    };
    mem_props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;

    let mut inner = DeviceInner {
        queue_families: HashMap::new(),
        default_queue: Some((fake_queue, 0)),
        swapchains: HashMap::new(),
        surface_force_linear: HashMap::new(),
        client: Some(DmabufClient::from_stream(client_stream)),
        client_attempted: true,
        next_generation: 1,
        next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
    };
    inner.queue_families.insert(fake_queue as usize, 0);

    let state = Arc::new(DeviceState {
        device_handle: fake_dev as usize,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        queue_present: Some(mock_next_present),
        queue_submit: Some(mock_queue_submit),
        queue_submit2: None,
        queue_submit2_khr: None,
        capture_funcs: Some(mock_capture_funcs()),
        mem_props,
        local_mods: None,
        has_drm_modifier: false,
        has_external_fence_fd: true,
        capture_enabled: true,
        virtual_swapchain_enabled: true,
        has_virtual_swapchain: AtomicBool::new(false),
        client_connect_lock: Mutex::new(()),
        queue_submit_locks: RwLock::new(HashMap::new()),
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    devices().write().insert(dispatch_key_val, state.clone());

    let next_present_before = NEXT_PRESENT_CALLS.load(Ordering::SeqCst);
    let next_destroy_before = NEXT_DESTROY_CALLS.load(Ordering::SeqCst);
    let copy_before = COPY_IMAGE_CALLS.load(Ordering::SeqCst);
    let submit_before = SUBMIT_CALLS.load(Ordering::SeqCst);

    let info = vk::VkSwapchainCreateInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        p_next: ptr::null(),
        flags: 0,
        surface: 0xABCD,
        min_image_count: 3,
        image_format: 44,
        image_color_space: 0,
        image_extent: vk::VkExtent2D {
            width: 1280,
            height: 720,
        },
        image_array_layers: 1,
        image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        p_queue_family_indices: ptr::null(),
        pre_transform: 0,
        composite_alpha: 0,
        present_mode: 0,
        clipped: vk::VK_TRUE,
        old_swapchain: 0,
    };

    let mut sc: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc) },
        vk::VK_SUCCESS
    );
    assert_eq!(sc, VIRTUAL_SWAPCHAIN_HANDLE_BASE);

    // vkGetSwapchainImagesKHR returns SLOTS images.
    let mut count = 0u32;
    assert_eq!(
        unsafe { get_swapchain_images_khr(fake_dev, sc, &mut count, ptr::null_mut()) },
        vk::VK_SUCCESS
    );
    assert_eq!(count as usize, SLOTS);

    // Acquire & present all SLOTS slots via vkAcquireNextImageKHR / vkAcquireNextImage2KHR.
    for expected in 0..SLOTS as u32 {
        let mut idx = u32::MAX;
        if expected % 2 == 0 {
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc, 0, 0x11, 0x22, &mut idx) },
                vk::VK_SUCCESS
            );
        } else {
            let acq_info = vk::VkAcquireNextImageInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_ACQUIRE_NEXT_IMAGE_INFO_KHR,
                p_next: ptr::null(),
                swapchain: sc,
                timeout: 0,
                semaphore: 0x33,
                fence: 0,
                device_mask: 1,
            };
            assert_eq!(
                unsafe { acquire_next_image2_khr(fake_dev, &acq_info, &mut idx) },
                vk::VK_SUCCESS
            );
        }
        assert_eq!(idx, expected);

        let mut result = vk::VK_ERROR_INITIALIZATION_FAILED;
        let present_info = vk::VkPresentInfoKHR {
            s_type: vk::VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
            p_next: ptr::null(),
            wait_semaphore_count: 0,
            p_wait_semaphores: ptr::null(),
            swapchain_count: 1,
            p_swapchains: &sc,
            p_image_indices: &idx,
            p_results: &mut result,
        };
        assert_eq!(
            unsafe { queue_present_khr(fake_queue, &present_info) },
            vk::VK_SUCCESS
        );
        assert_eq!(result, vk::VK_SUCCESS);
    }

    // Zero next_present and zero vkCmdCopyImage calls on virtual swapchains!
    assert_eq!(
        NEXT_PRESENT_CALLS.load(Ordering::SeqCst),
        next_present_before
    );
    assert_eq!(COPY_IMAGE_CALLS.load(Ordering::SeqCst), copy_before);
    // Each acquire (signaling semaphore/fence) + each present submitted to the queue.
    assert!(SUBMIT_CALLS.load(Ordering::SeqCst) - submit_before >= SLOTS * 2);

    // All slots busy -> timeout == 0 returns VK_NOT_READY; short timeout returns VK_TIMEOUT.
    let mut idx = 0u32;
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc, 0, 0, 0, &mut idx) },
        vk::VK_NOT_READY
    );
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc, 2_000_000, 0, 0, &mut idx) },
        vk::VK_TIMEOUT
    );

    // Release slot 0 -> acquire succeeds again.
    send_msg_with_fds(
        host_stream.as_raw_fd(),
        &DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: 0,
        })
        .encode(),
        &[],
    )
    .expect("send release");
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc, 5_000_000, 0, 0, &mut idx) },
        vk::VK_SUCCESS
    );
    assert_eq!(idx, 0);

    // SurfaceReject -> VK_ERROR_OUT_OF_DATE_KHR.
    send_msg_with_fds(
        host_stream.as_raw_fd(),
        &DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 1,
            force_linear: true,
        })
        .encode(),
        &[],
    )
    .expect("send reject");
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc, 0, 0, 0, &mut idx) },
        vk::VK_ERROR_OUT_OF_DATE_KHR
    );

    // Creating an ineligible swapchain with old_swapchain = virtual handle must fall
    // back to next_create with old_swapchain stripped to 0!
    let mut fallback_info = info;
    fallback_info.image_array_layers = 2;
    fallback_info.old_swapchain = sc;
    let mut real_sc: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &fallback_info, ptr::null(), &mut real_sc) },
        vk::VK_SUCCESS
    );
    assert_eq!(real_sc, 0x9999);
    assert_eq!(NEXT_CREATE_OLD_SC.load(Ordering::SeqCst), 0);

    // Destroying virtual swapchain must NOT call next_destroy.
    unsafe { destroy_swapchain_khr(fake_dev, sc, ptr::null()) };
    assert_eq!(
        NEXT_DESTROY_CALLS.load(Ordering::SeqCst),
        next_destroy_before
    );
    assert!(!state.has_virtual_swapchain.load(Ordering::Acquire));

    devices().write().remove(&dispatch_key_val);
}

#[test]
fn multi_swapchain_drain_routes_releases_and_retires_replaced_swapchain() {
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");

    let dispatch_key_val: usize = 0xCAFE_BABE_1234_5678;
    let mut fake_dev_obj: usize = dispatch_key_val;
    let mut fake_queue_obj: usize = dispatch_key_val;
    let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
    let fake_queue = (&mut fake_queue_obj as *mut usize).cast::<c_void>();

    let mut mem_props = vk::VkPhysicalDeviceMemoryProperties {
        memory_type_count: 1,
        ..Default::default()
    };
    mem_props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;

    let mut inner = DeviceInner {
        queue_families: HashMap::new(),
        default_queue: Some((fake_queue, 0)),
        swapchains: HashMap::new(),
        surface_force_linear: HashMap::new(),
        client: Some(DmabufClient::from_stream(client_stream)),
        client_attempted: true,
        next_generation: 1,
        next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
    };
    inner.queue_families.insert(fake_queue as usize, 0);

    let state = Arc::new(DeviceState {
        device_handle: fake_dev as usize,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        queue_present: Some(mock_next_present),
        queue_submit: Some(mock_queue_submit),
        queue_submit2: None,
        queue_submit2_khr: None,
        capture_funcs: Some(mock_capture_funcs()),
        mem_props,
        local_mods: None,
        has_drm_modifier: false,
        has_external_fence_fd: true,
        capture_enabled: true,
        virtual_swapchain_enabled: true,
        has_virtual_swapchain: AtomicBool::new(false),
        client_connect_lock: Mutex::new(()),
        queue_submit_locks: RwLock::new(HashMap::new()),
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    devices().write().insert(dispatch_key_val, state);

    let info = vk::VkSwapchainCreateInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        p_next: ptr::null(),
        flags: 0,
        surface: 0x1111,
        min_image_count: 3,
        image_format: 44,
        image_color_space: 0,
        image_extent: vk::VkExtent2D {
            width: 640,
            height: 360,
        },
        image_array_layers: 1,
        image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        p_queue_family_indices: ptr::null(),
        pre_transform: 0,
        composite_alpha: 0,
        present_mode: 0,
        clipped: vk::VK_TRUE,
        old_swapchain: 0,
    };

    let mut sc1: vk::VkSwapchainKHR = 0;
    let mut sc2: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc1) },
        vk::VK_SUCCESS
    );
    let mut info2 = info;
    info2.surface = 0x2222;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info2, ptr::null(), &mut sc2) },
        vk::VK_SUCCESS
    );

    // Exhaust all SLOTS on sc2 (generation 2).
    for _ in 0..SLOTS {
        let mut idx = 0u32;
        assert_eq!(
            unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx) },
            vk::VK_SUCCESS
        );
        let present_info = vk::VkPresentInfoKHR {
            s_type: vk::VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
            p_next: ptr::null(),
            wait_semaphore_count: 0,
            p_wait_semaphores: ptr::null(),
            swapchain_count: 1,
            p_swapchains: &sc2,
            p_image_indices: &idx,
            p_results: ptr::null_mut(),
        };
        assert_eq!(
            unsafe { queue_present_khr(fake_queue, &present_info) },
            vk::VK_SUCCESS
        );
    }
    let mut idx = 0u32;
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx) },
        vk::VK_NOT_READY
    );

    // Host sends Release for sc2 (generation 2, slot 0), but sc1 drains the socket first.
    send_msg_with_fds(
        host_stream.as_raw_fd(),
        &DmabufMsg::Release(DmabufRelease {
            generation: 2,
            slot: 0,
        })
        .encode(),
        &[],
    )
    .expect("send release");
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc1, 0, 0, 0, &mut idx) },
        vk::VK_SUCCESS
    );

    // sc2 MUST still see its Release and acquire slot 0 (not deadlock!).
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx) },
        vk::VK_SUCCESS
    );
    assert_eq!(idx, 0);

    // Replacing sc1 via old_swapchain retires sc1.
    let mut info3 = info;
    info3.old_swapchain = sc1;
    let mut sc3: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info3, ptr::null(), &mut sc3) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc1, 0, 0, 0, &mut idx) },
        vk::VK_ERROR_OUT_OF_DATE_KHR
    );

    unsafe {
        destroy_swapchain_khr(fake_dev, sc1, ptr::null());
        destroy_swapchain_khr(fake_dev, sc2, ptr::null());
        destroy_swapchain_khr(fake_dev, sc3, ptr::null());
    }
    devices().write().remove(&dispatch_key_val);
}

#[test]
fn prepare_connected_client_drops_dead_client_and_create_swapchain_clears_stale_dead_client() {
    // 1. If the peer disconnects during the HostCaps wait, prepare_connected_client
    //    must discard the dead DmabufClient instead of storing it in DeviceInner.
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    drop(host_stream);
    let client = DmabufClient::from_stream(client_stream);
    assert!(
        prepare_connected_client(Some(client), true, Duration::from_millis(200)).is_none(),
        "dead client after HostCaps wait must not be retained"
    );

    // 2. If DeviceInner already holds a dead client, create_swapchain_khr must clear
    //    inner.client to None and fall back cleanly to the real WSI swapchain.
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    drop(host_stream);
    let mut dead_client = DmabufClient::from_stream(client_stream);
    dead_client.wait_for_host_caps(Duration::from_millis(50));
    assert!(dead_client.is_dead());

    let dispatch_key_val: usize = 0xDEAD_BEEF_CAFE_0423;
    let mut fake_dev_obj: usize = dispatch_key_val;
    let mut fake_queue_obj: usize = dispatch_key_val;
    let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
    let fake_queue = (&mut fake_queue_obj as *mut usize).cast::<c_void>();

    let mut mem_props = vk::VkPhysicalDeviceMemoryProperties {
        memory_type_count: 1,
        ..Default::default()
    };
    mem_props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;

    let mut inner = DeviceInner {
        queue_families: HashMap::new(),
        default_queue: Some((fake_queue, 0)),
        swapchains: HashMap::new(),
        surface_force_linear: HashMap::new(),
        client: Some(dead_client),
        client_attempted: true,
        next_generation: 1,
        next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
    };
    inner.queue_families.insert(fake_queue as usize, 0);

    let state = Arc::new(DeviceState {
        device_handle: fake_dev as usize,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        queue_present: Some(mock_next_present),
        queue_submit: Some(mock_queue_submit),
        queue_submit2: None,
        queue_submit2_khr: None,
        capture_funcs: Some(mock_capture_funcs()),
        mem_props,
        local_mods: None,
        has_drm_modifier: false,
        has_external_fence_fd: true,
        capture_enabled: true,
        virtual_swapchain_enabled: true,
        has_virtual_swapchain: AtomicBool::new(false),
        client_connect_lock: Mutex::new(()),
        queue_submit_locks: RwLock::new(HashMap::new()),
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    devices().write().insert(dispatch_key_val, state.clone());

    let info = vk::VkSwapchainCreateInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        p_next: ptr::null(),
        flags: 0,
        surface: 0x3333,
        min_image_count: 3,
        image_format: 44,
        image_color_space: 0,
        image_extent: vk::VkExtent2D {
            width: 640,
            height: 360,
        },
        image_array_layers: 1,
        image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        p_queue_family_indices: ptr::null(),
        pre_transform: 0,
        composite_alpha: 0,
        present_mode: 0,
        clipped: vk::VK_TRUE,
        old_swapchain: 0,
    };

    let mut sc: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc) },
        vk::VK_SUCCESS
    );
    assert!(
        sc != 0 && sc < VIRTUAL_SWAPCHAIN_HANDLE_BASE,
        "expected real WSI fallback"
    );
    assert!(
        state.inner.lock().client.is_none(),
        "stale dead DmabufClient must be cleared from DeviceInner"
    );

    devices().write().remove(&dispatch_key_val);
}

#[test]
fn per_queue_submit_locks_do_not_serialize_distinct_queues() {
    let state = Arc::new(DeviceState {
        device_handle: 0,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: None,
        destroy_swapchain: None,
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        queue_present: None,
        queue_submit: None,
        queue_submit2: None,
        queue_submit2_khr: None,
        capture_funcs: None,
        mem_props: unsafe { std::mem::zeroed() },
        local_mods: None,
        has_drm_modifier: false,
        has_external_fence_fd: false,
        capture_enabled: true,
        virtual_swapchain_enabled: true,
        has_virtual_swapchain: AtomicBool::new(true),
        client_connect_lock: Mutex::new(()),
        queue_submit_locks: RwLock::new(HashMap::new()),
        inner: Mutex::new(DeviceInner {
            queue_families: HashMap::new(),
            default_queue: None,
            swapchains: HashMap::new(),
            surface_force_linear: HashMap::new(),
            client: None,
            client_attempted: false,
            next_generation: 1,
            next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
        }),
        pacer: Mutex::new(FramePacer::default()),
    });

    let q1 = 0x1001usize as vk::VkQueue;
    let q2 = 0x1002usize as vk::VkQueue;
    state.ensure_queue_lock(q1);
    state.ensure_queue_lock(q2);
    assert!(Arc::ptr_eq(&state.queue_lock(q1), &state.queue_lock(q1)));
    assert!(!Arc::ptr_eq(&state.queue_lock(q1), &state.queue_lock(q2)));

    // Two distinct queues can hold their submit locks concurrently without blocking.
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let s1 = Arc::clone(&state);
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        let lock = s1.queue_lock(0x1001usize as vk::VkQueue);
        let _g = lock.lock();
        b1.wait();
    });
    {
        let lock = state.queue_lock(q2);
        let _g = lock.lock();
        barrier.wait();
    }
    t1.join().expect("queue 1 thread completed");

    // `with_all_queues_locked` drains active per-queue locks before running.
    let all_done = Arc::new(AtomicBool::new(false));
    let s2 = Arc::clone(&state);
    let done_clone = Arc::clone(&all_done);
    let q1_lock = state.queue_lock(q1);
    let q1_guard = q1_lock.lock();
    let t2 = std::thread::spawn(move || {
        s2.with_all_queues_locked(|| {
            done_clone.store(true, Ordering::Release);
        });
    });
    std::thread::sleep(Duration::from_millis(20));
    assert!(
        !all_done.load(Ordering::Acquire),
        "with_all_queues_locked must wait for active per-queue lock"
    );
    drop(q1_guard);
    t2.join().expect("all-queues thread completed");
    assert!(all_done.load(Ordering::Acquire));
}
