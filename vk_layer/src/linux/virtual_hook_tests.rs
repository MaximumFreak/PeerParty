use std::ffi::c_char;
use std::ptr;
use std::time::Duration;

use crate::virtual_swapchain::VIRTUAL_SWAPCHAIN_HANDLE_BASE;

use super::lifecycle::{destroy_device, get_device_queue, get_device_queue2};
use super::swapchain::*;
use super::*;
use std::ffi::c_int;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::dmabuf::{DmabufMsg, DmabufRelease, DmabufSurfaceReject};

use crate::ipc::send_msg_with_fds;

struct MockHookState {
    next_present_calls: AtomicUsize,
    next_destroy_calls: AtomicUsize,
    next_create_old_sc: AtomicUsize,
    copy_image_calls: AtomicUsize,
    submit_calls: AtomicUsize,
    submit2_calls: AtomicUsize,
    submit2_khr_calls: AtomicUsize,
    queue_out_1: AtomicUsize,
    queue_out_2: AtomicUsize,
}

impl MockHookState {
    const fn new() -> Self {
        Self {
            next_present_calls: AtomicUsize::new(0),
            next_destroy_calls: AtomicUsize::new(0),
            next_create_old_sc: AtomicUsize::new(usize::MAX),
            copy_image_calls: AtomicUsize::new(0),
            submit_calls: AtomicUsize::new(0),
            submit2_calls: AtomicUsize::new(0),
            submit2_khr_calls: AtomicUsize::new(0),
            queue_out_1: AtomicUsize::new(0),
            queue_out_2: AtomicUsize::new(0),
        }
    }

    fn reset(&self) {
        self.next_present_calls.store(0, Ordering::SeqCst);
        self.next_destroy_calls.store(0, Ordering::SeqCst);
        self.next_create_old_sc.store(usize::MAX, Ordering::SeqCst);
        self.copy_image_calls.store(0, Ordering::SeqCst);
        self.submit_calls.store(0, Ordering::SeqCst);
        self.submit2_calls.store(0, Ordering::SeqCst);
        self.submit2_khr_calls.store(0, Ordering::SeqCst);
        self.queue_out_1.store(0, Ordering::SeqCst);
        self.queue_out_2.store(0, Ordering::SeqCst);
    }
}

static MOCK_STATE: MockHookState = MockHookState::new();
static MOCK_HANDLE_SEQ: AtomicUsize = AtomicUsize::new(500);
static TEST_SERIAL: Mutex<()> = Mutex::new(());

/// RAII test fixture that serializes tests touching `DEVICES`, `FAST_QUEUE_TABLE`,
/// and global Vulkan FFI mock counters, resetting mock state and removing all
/// registered devices/fast-queue slots on drop (including across panics).
#[must_use = "dropping the guard releases test serialization and cleans up registered devices"]
struct VirtualHookTestGuard {
    registered_devices: Vec<usize>,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl VirtualHookTestGuard {
    fn new() -> Self {
        let serial = TEST_SERIAL.lock();
        MOCK_STATE.reset();
        Self {
            registered_devices: Vec::new(),
            _serial: serial,
        }
    }

    fn register_device(&mut self, dispatch_key: usize, state: Arc<DeviceState>) {
        self.track_device_key(dispatch_key);
        devices().write().insert(dispatch_key, state);
    }

    fn track_device_key(&mut self, dispatch_key: usize) {
        if !self.registered_devices.contains(&dispatch_key) {
            self.registered_devices.push(dispatch_key);
        }
    }

    fn set_mock_queues(&self, q1: vk::VkQueue, q2: vk::VkQueue) {
        MOCK_STATE.queue_out_1.store(q1 as usize, Ordering::SeqCst);
        MOCK_STATE.queue_out_2.store(q2 as usize, Ordering::SeqCst);
    }

    fn next_present_calls(&self) -> usize {
        MOCK_STATE.next_present_calls.load(Ordering::SeqCst)
    }

    fn next_destroy_calls(&self) -> usize {
        MOCK_STATE.next_destroy_calls.load(Ordering::SeqCst)
    }

    fn next_create_old_sc(&self) -> usize {
        MOCK_STATE.next_create_old_sc.load(Ordering::SeqCst)
    }

    fn copy_image_calls(&self) -> usize {
        MOCK_STATE.copy_image_calls.load(Ordering::SeqCst)
    }

    fn submit_calls(&self) -> usize {
        MOCK_STATE.submit_calls.load(Ordering::SeqCst)
    }

    fn submit2_calls(&self) -> usize {
        MOCK_STATE.submit2_calls.load(Ordering::SeqCst)
    }

    fn submit2_khr_calls(&self) -> usize {
        MOCK_STATE.submit2_khr_calls.load(Ordering::SeqCst)
    }
}

impl Drop for VirtualHookTestGuard {
    fn drop(&mut self) {
        for key in self.registered_devices.drain(..) {
            devices().write().remove(&key);
            clear_fast_queues_for_device(key);
        }
        MOCK_STATE.reset();
    }
}

unsafe extern "C" fn mock_gdpa(_: vk::VkDevice, _: *const c_char) -> vk::PfnVkVoidFunction {
    None
}
unsafe extern "C" fn mock_next_create(
    _: vk::VkDevice,
    info: *const vk::VkSwapchainCreateInfoKHR,
    _: *const c_void,
    out: *mut vk::VkSwapchainKHR,
) -> vk::VkResult {
    MOCK_STATE
        .next_create_old_sc
        .store(unsafe { (*info).old_swapchain } as usize, Ordering::SeqCst);
    unsafe { *out = 0x9999 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_next_destroy(_: vk::VkDevice, _: vk::VkSwapchainKHR, _: *const c_void) {
    MOCK_STATE.next_destroy_calls.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn mock_next_present(
    _: vk::VkQueue,
    _: *const vk::VkPresentInfoKHR,
) -> vk::VkResult {
    MOCK_STATE.next_present_calls.fetch_add(1, Ordering::SeqCst);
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
    MOCK_STATE.copy_image_calls.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn mock_queue_submit(
    _: vk::VkQueue,
    _: u32,
    _: *const vk::VkSubmitInfo,
    _: vk::VkFence,
) -> vk::VkResult {
    MOCK_STATE.submit_calls.fetch_add(1, Ordering::SeqCst);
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
    let mut env = VirtualHookTestGuard::new();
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
        dispatch_key: dispatch_key_val,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        release_swapchain_images_ext: None,
        release_swapchain_images_khr: None,
        wait_for_present_khr: None,
        wait_for_present2_khr: None,
        set_swapchain_present_timing_queue_size_ext: None,
        get_swapchain_timing_properties_ext: None,
        get_swapchain_time_domain_properties_ext: None,
        get_past_presentation_timing_ext: None,
        get_calibrated_timestamps_khr: None,
        get_calibrated_timestamps_ext: None,
        set_hdr_metadata_ext: None,
        set_latency_sleep_mode_nv: None,
        set_latency_marker_nv: None,
        latency_sleep_nv: None,
        get_latency_timings_nv: None,
        signal_semaphore: None,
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
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    env.register_device(dispatch_key_val, state.clone());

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
    assert_eq!(env.next_present_calls(), 0);
    assert_eq!(env.copy_image_calls(), 0);
    // Each acquire (signaling semaphore/fence) + each present submitted to the queue.
    assert!(env.submit_calls() >= SLOTS * 2);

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
    assert_eq!(env.next_create_old_sc(), 0);

    // Destroying virtual swapchain must NOT call next_destroy.
    unsafe { destroy_swapchain_khr(fake_dev, sc, ptr::null()) };
    assert_eq!(env.next_destroy_calls(), 0);
    assert!(!state.has_virtual_swapchain.load(Ordering::Acquire));
}

#[test]
fn multi_swapchain_drain_routes_releases_and_retires_replaced_swapchain() {
    let mut env = VirtualHookTestGuard::new();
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
        dispatch_key: dispatch_key_val,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        release_swapchain_images_ext: None,
        release_swapchain_images_khr: None,
        wait_for_present_khr: None,
        wait_for_present2_khr: None,
        set_swapchain_present_timing_queue_size_ext: None,
        get_swapchain_timing_properties_ext: None,
        get_swapchain_time_domain_properties_ext: None,
        get_past_presentation_timing_ext: None,
        get_calibrated_timestamps_khr: None,
        get_calibrated_timestamps_ext: None,
        set_hdr_metadata_ext: None,
        set_latency_sleep_mode_nv: None,
        set_latency_marker_nv: None,
        latency_sleep_nv: None,
        get_latency_timings_nv: None,
        signal_semaphore: None,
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
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    env.register_device(dispatch_key_val, state);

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
}

#[test]
fn prepare_connected_client_drops_dead_client_and_create_swapchain_clears_stale_dead_client() {
    let mut env = VirtualHookTestGuard::new();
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
        dispatch_key: dispatch_key_val,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        release_swapchain_images_ext: None,
        release_swapchain_images_khr: None,
        wait_for_present_khr: None,
        wait_for_present2_khr: None,
        set_swapchain_present_timing_queue_size_ext: None,
        get_swapchain_timing_properties_ext: None,
        get_swapchain_time_domain_properties_ext: None,
        get_past_presentation_timing_ext: None,
        get_calibrated_timestamps_khr: None,
        get_calibrated_timestamps_ext: None,
        set_hdr_metadata_ext: None,
        set_latency_sleep_mode_nv: None,
        set_latency_marker_nv: None,
        latency_sleep_nv: None,
        get_latency_timings_nv: None,
        signal_semaphore: None,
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
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    env.register_device(dispatch_key_val, state.clone());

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
}

unsafe extern "C" fn mock_queue_submit2(
    _: vk::VkQueue,
    _: u32,
    _: *const c_void,
    _: vk::VkFence,
) -> vk::VkResult {
    MOCK_STATE.submit2_calls.fetch_add(1, Ordering::SeqCst);
    vk::VK_SUCCESS
}

unsafe extern "C" fn mock_queue_submit2_khr(
    _: vk::VkQueue,
    _: u32,
    _: *const c_void,
    _: vk::VkFence,
) -> vk::VkResult {
    MOCK_STATE.submit2_khr_calls.fetch_add(1, Ordering::SeqCst);
    vk::VK_SUCCESS
}

unsafe extern "C" fn mock_get_device_queue(
    _: vk::VkDevice,
    _: u32,
    _: u32,
    p_queue: *mut vk::VkQueue,
) {
    unsafe { *p_queue = MOCK_STATE.queue_out_1.load(Ordering::SeqCst) as vk::VkQueue };
}

unsafe extern "C" fn mock_get_device_queue2(
    _: vk::VkDevice,
    _: *const vk::VkDeviceQueueInfo2,
    p_queue: *mut vk::VkQueue,
) {
    unsafe { *p_queue = MOCK_STATE.queue_out_2.load(Ordering::SeqCst) as vk::VkQueue };
}

fn make_submit_test_device(device_handle: usize, dispatch_key: usize) -> Arc<DeviceState> {
    Arc::new(DeviceState {
        device_handle,
        dispatch_key,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: Some(mock_get_device_queue),
        get_device_queue2: Some(mock_get_device_queue2),
        create_swapchain: None,
        destroy_swapchain: None,
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        release_swapchain_images_ext: None,
        release_swapchain_images_khr: None,
        wait_for_present_khr: None,
        wait_for_present2_khr: None,
        set_swapchain_present_timing_queue_size_ext: None,
        get_swapchain_timing_properties_ext: None,
        get_swapchain_time_domain_properties_ext: None,
        get_past_presentation_timing_ext: None,
        get_calibrated_timestamps_khr: None,
        get_calibrated_timestamps_ext: None,
        set_hdr_metadata_ext: None,
        set_latency_sleep_mode_nv: None,
        set_latency_marker_nv: None,
        latency_sleep_nv: None,
        get_latency_timings_nv: None,
        signal_semaphore: None,
        queue_present: None,
        queue_submit: Some(mock_queue_submit),
        queue_submit2: Some(mock_queue_submit2),
        queue_submit2_khr: Some(mock_queue_submit2_khr),
        capture_funcs: None,
        mem_props: unsafe { std::mem::zeroed() },
        local_mods: None,
        has_drm_modifier: false,
        has_external_fence_fd: false,
        capture_enabled: true,
        virtual_swapchain_enabled: true,
        has_virtual_swapchain: AtomicBool::new(false),
        client_connect_lock: Mutex::new(()),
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
    })
}

#[test]
fn fast_queue_table_register_lookup_hit_miss_and_submit_hooks() {
    let mut env = VirtualHookTestGuard::new();
    let dev_key: usize = 0xFEED_1000_0001;
    let mut fake_dev_obj: usize = dev_key;
    let mut fake_q1_obj: usize = dev_key;
    let mut fake_q2_obj: usize = dev_key;
    let mut fake_q_unreg_obj: usize = dev_key;
    let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
    let fake_q1 = (&mut fake_q1_obj as *mut usize).cast::<c_void>();
    let fake_q2 = (&mut fake_q2_obj as *mut usize).cast::<c_void>();
    let fake_q_unreg = (&mut fake_q_unreg_obj as *mut usize).cast::<c_void>();

    env.set_mock_queues(fake_q1, fake_q2);

    let state = make_submit_test_device(fake_dev as usize, dev_key);
    env.register_device(dev_key, Arc::clone(&state));

    // Register via get_device_queue and get_device_queue2.
    let mut out_q1: vk::VkQueue = ptr::null_mut();
    unsafe { get_device_queue(fake_dev, 0, 0, &mut out_q1) };
    assert_eq!(out_q1, fake_q1);
    assert!(is_in_fast_queue_table(fake_q1 as usize));

    let q2_info = vk::VkDeviceQueueInfo2 {
        s_type: 0,
        p_next: ptr::null(),
        flags: 0,
        queue_family_index: 1,
        queue_index: 0,
    };
    let mut out_q2: vk::VkQueue = ptr::null_mut();
    unsafe { get_device_queue2(fake_dev, &q2_info, &mut out_q2) };
    assert_eq!(out_q2, fake_q2);
    assert!(is_in_fast_queue_table(fake_q2 as usize));
    assert!(!is_in_fast_queue_table(fake_q_unreg as usize));

    // Virtual swapchain flag propagates to fast slots.
    state.set_has_virtual_swapchain(true);
    let slot1 = fast_queue_slot(fake_q1 as usize).expect("q1 in fast table");
    assert!(slot1.is_active());

    // Temporarily remove device from DEVICES to prove queue_submit* hits the fast table
    // without touching DEVICES.
    devices().write().remove(&dev_key);
    assert_eq!(
        unsafe { queue_submit(fake_q1, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        unsafe { queue_submit2(fake_q1, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        unsafe { queue_submit2_khr(fake_q2, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(env.submit_calls(), 1);
    assert_eq!(env.submit2_calls(), 1);
    assert_eq!(env.submit2_khr_calls(), 1);

    // Unregistered queue misses the fast table and fails when absent from DEVICES,
    // then succeeds via DEVICES fallback once restored.
    assert_eq!(
        unsafe { queue_submit(fake_q_unreg, 0, ptr::null(), 0) },
        vk::VK_ERROR_INITIALIZATION_FAILED
    );
    devices().write().insert(dev_key, Arc::clone(&state));
    assert_eq!(
        unsafe { queue_submit(fake_q_unreg, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(env.submit_calls(), 2);

    // destroy_device clears all fast slots owned by this device.
    unsafe { destroy_device(fake_dev, ptr::null()) };
    assert!(!is_in_fast_queue_table(fake_q1 as usize));
    assert!(!is_in_fast_queue_table(fake_q2 as usize));
    assert!(!is_in_fast_queue_table(fake_q_unreg as usize));
}

#[test]
fn fast_queue_table_overflow_fallback_and_slot_reuse() {
    let mut env = VirtualHookTestGuard::new();
    let dev_key: usize = 0xFEED_2000_0001;
    let total = FAST_QUEUE_SLOTS + 4;
    let mut queue_objs = vec![dev_key; total];
    let queues: Vec<vk::VkQueue> = queue_objs
        .iter_mut()
        .map(|o| (o as *mut usize).cast::<c_void>())
        .collect();

    let state = make_submit_test_device(0, dev_key);
    state.set_has_virtual_swapchain(true);
    env.register_device(dev_key, Arc::clone(&state));

    for &q in &queues {
        state.ensure_queue_lock(q);
    }

    let fast_count = queues
        .iter()
        .filter(|&&q| is_in_fast_queue_table(q as usize))
        .count();
    let overflow_count = total - fast_count;
    assert!(fast_count > 0, "expected queues to claim fast table slots");
    assert!(
        fast_count <= FAST_QUEUE_SLOTS,
        "cannot exceed fixed fast slot count"
    );
    assert!(
        overflow_count >= 4,
        "queues beyond FAST_QUEUE_SLOTS must spill into overflow map"
    );

    // Overflow queue still works via DEVICES fallback and serializes concurrent submits.
    let overflow_q = *queues
        .iter()
        .find(|&&q| !is_in_fast_queue_table(q as usize))
        .expect("at least one overflow queue");
    assert_eq!(
        unsafe { queue_submit(overflow_q, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(env.submit_calls(), 1);

    let overflow_addr = overflow_q as usize;
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let s = Arc::clone(&state);
        let active = Arc::clone(&active);
        let max_active = Arc::clone(&max_active);
        let start = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            start.wait();
            for _ in 0..20 {
                let qlock = s.queue_lock(overflow_addr as vk::VkQueue);
                let _g = qlock.lock();
                let prev = active.fetch_add(1, Ordering::SeqCst);
                max_active.fetch_max(prev + 1, Ordering::SeqCst);
                std::thread::yield_now();
                active.fetch_sub(1, Ordering::SeqCst);
            }
        }));
    }
    for h in handles {
        h.join().expect("overflow worker completed");
    }
    assert_eq!(max_active.load(Ordering::SeqCst), 1);

    // Clearing the device frees all its fast slots for immediate reuse.
    devices().write().remove(&dev_key);
    clear_fast_queues_for_device(dev_key);
    for &q in &queues {
        assert!(!is_in_fast_queue_table(q as usize));
    }

    let reused_key: usize = 0xFEED_2000_0002;
    env.track_device_key(reused_key);
    let reused_state = make_submit_test_device(0, reused_key);
    let reused_q = 0xFEED_2999usize as vk::VkQueue;
    reused_state.ensure_queue_lock(reused_q);
    assert!(
        is_in_fast_queue_table(reused_q as usize),
        "freed fast slot must be reusable after device cleanup"
    );
}

#[test]
fn fast_queue_table_destroy_device_clears_only_owning_device() {
    let mut env = VirtualHookTestGuard::new();
    let key_a: usize = 0xFEED_3000_0001;
    let key_b: usize = 0xFEED_3000_0002;
    let mut dev_a_obj: usize = key_a;
    let mut dev_b_obj: usize = key_b;
    let dev_a = (&mut dev_a_obj as *mut usize).cast::<c_void>();
    let dev_b = (&mut dev_b_obj as *mut usize).cast::<c_void>();

    let state_a = make_submit_test_device(dev_a as usize, key_a);
    let state_b = make_submit_test_device(dev_b as usize, key_b);
    env.register_device(key_a, Arc::clone(&state_a));
    env.register_device(key_b, Arc::clone(&state_b));

    let qa = 0xFEED_3101usize as vk::VkQueue;
    let qb = 0xFEED_3201usize as vk::VkQueue;
    state_a.ensure_queue_lock(qa);
    state_b.ensure_queue_lock(qb);
    assert!(is_in_fast_queue_table(qa as usize));
    assert!(is_in_fast_queue_table(qb as usize));

    unsafe { destroy_device(dev_a, ptr::null()) };
    assert!(!is_in_fast_queue_table(qa as usize));
    assert!(
        is_in_fast_queue_table(qb as usize),
        "destroying device A must not clear device B's fast queue slots"
    );

    unsafe { destroy_device(dev_b, ptr::null()) };
    assert!(!is_in_fast_queue_table(qb as usize));
}

#[test]
fn retired_swapchain_present_returns_out_of_date_and_preserves_replacement() {
    let mut env = VirtualHookTestGuard::new();
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");

    let dispatch_key_val: usize = 0xDEAD_BEEF_5555_0001;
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
        dispatch_key: dispatch_key_val,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        release_swapchain_images_ext: None,
        release_swapchain_images_khr: None,
        wait_for_present_khr: None,
        wait_for_present2_khr: None,
        set_swapchain_present_timing_queue_size_ext: None,
        get_swapchain_timing_properties_ext: None,
        get_swapchain_time_domain_properties_ext: None,
        get_past_presentation_timing_ext: None,
        get_calibrated_timestamps_khr: None,
        get_calibrated_timestamps_ext: None,
        set_hdr_metadata_ext: None,
        set_latency_sleep_mode_nv: None,
        set_latency_marker_nv: None,
        latency_sleep_nv: None,
        get_latency_timings_nv: None,
        signal_semaphore: None,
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
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    env.register_device(dispatch_key_val, state.clone());

    let info_small = vk::VkSwapchainCreateInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        p_next: ptr::null(),
        flags: 0,
        surface: 0x7777,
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

    let mut sc1: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info_small, ptr::null(), &mut sc1) },
        vk::VK_SUCCESS
    );
    let mut acquired_idx = u32::MAX;
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc1, 0, 0, 0, &mut acquired_idx) },
        vk::VK_SUCCESS
    );
    assert_eq!(acquired_idx, 0);

    // Resize recreate with old_swapchain = sc1 retires sc1 while slot 0 is acquired.
    let mut info_resized = info_small;
    info_resized.image_extent = vk::VkExtent2D {
        width: 1920,
        height: 1080,
    };
    info_resized.old_swapchain = sc1;
    let mut sc2: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info_resized, ptr::null(), &mut sc2) },
        vk::VK_SUCCESS
    );
    assert_ne!(sc1, sc2);

    // Presenting the previously acquired slot on retired sc1 must return OUT_OF_DATE
    // without forwarding to next_present.
    let mut res = vk::VK_SUCCESS;
    let present_retired = vk::VkPresentInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
        p_next: ptr::null(),
        wait_semaphore_count: 0,
        p_wait_semaphores: ptr::null(),
        swapchain_count: 1,
        p_swapchains: &sc1,
        p_image_indices: &acquired_idx,
        p_results: &mut res,
    };
    assert_eq!(
        unsafe { queue_present_khr(fake_queue, &present_retired) },
        vk::VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(res, vk::VK_ERROR_OUT_OF_DATE_KHR);
    assert_eq!(env.next_present_calls(), 0);

    // Destroying retired sc1 keeps has_virtual_swapchain true while sc2 is active.
    unsafe { destroy_swapchain_khr(fake_dev, sc1, ptr::null()) };
    assert!(state.has_virtual_swapchain.load(Ordering::Acquire));

    // Stale Release for generation 1 does not corrupt sc2 (generation 2).
    send_msg_with_fds(
        host_stream.as_raw_fd(),
        &DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: 0,
        })
        .encode(),
        &[],
    )
    .expect("send stale release");

    let mut idx2 = u32::MAX;
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx2) },
        vk::VK_SUCCESS
    );
    assert_eq!(idx2, 0);

    // Mixed [virtual sc2, real 0x9999] present forwards only the real swapchain and
    // scatters per-swapchain results cleanly.
    let mixed_scs = [sc2, 0x9999];
    let mixed_imgs = [idx2, 0u32];
    let mut mixed_results = [vk::VK_ERROR_INITIALIZATION_FAILED; 2];
    let mixed_present = vk::VkPresentInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
        p_next: ptr::null(),
        wait_semaphore_count: 0,
        p_wait_semaphores: ptr::null(),
        swapchain_count: 2,
        p_swapchains: mixed_scs.as_ptr(),
        p_image_indices: mixed_imgs.as_ptr(),
        p_results: mixed_results.as_mut_ptr(),
    };
    assert_eq!(
        unsafe { queue_present_khr(fake_queue, &mixed_present) },
        vk::VK_SUCCESS
    );
    assert_eq!(mixed_results, [vk::VK_SUCCESS, vk::VK_SUCCESS]);
    assert_eq!(env.next_present_calls(), 1);

    // SurfaceReject(force_linear: true) on sc2 records surface_force_linear and lets a
    // recreated sc3 recover cleanly on the same surface.
    send_msg_with_fds(
        host_stream.as_raw_fd(),
        &DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 2,
            force_linear: true,
        })
        .encode(),
        &[],
    )
    .expect("send reject");
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx2) },
        vk::VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(
        state
            .inner
            .lock()
            .surface_force_linear
            .get(&0x7777)
            .copied(),
        Some(true)
    );

    let mut info_recover = info_resized;
    info_recover.old_swapchain = sc2;
    let mut sc3: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &info_recover, ptr::null(), &mut sc3) },
        vk::VK_SUCCESS
    );
    let mut idx3 = u32::MAX;
    assert_eq!(
        unsafe { acquire_next_image_khr(fake_dev, sc3, 0, 0, 0, &mut idx3) },
        vk::VK_SUCCESS
    );
    assert_eq!(idx3, 0);

    unsafe {
        destroy_swapchain_khr(fake_dev, sc2, ptr::null());
        destroy_swapchain_khr(fake_dev, sc3, ptr::null());
    }
    assert!(!state.has_virtual_swapchain.load(Ordering::Acquire));
}

#[test]
fn dxvk_swapchain_extension_hooks_short_circuit_virtual_and_forward_real() {
    static WAIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static WAIT2_CALLS: AtomicUsize = AtomicUsize::new(0);
    static TIMING_QUEUE_CALLS: AtomicUsize = AtomicUsize::new(0);
    static TIMING_PROPS_CALLS: AtomicUsize = AtomicUsize::new(0);
    static TIME_DOMAINS_CALLS: AtomicUsize = AtomicUsize::new(0);
    static PAST_TIMING_CALLS: AtomicUsize = AtomicUsize::new(0);
    static CALIBRATED_KHR_CALLS: AtomicUsize = AtomicUsize::new(0);
    static CALIBRATED_EXT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static HDR_CALLS: AtomicUsize = AtomicUsize::new(0);
    static HDR_LAST_COUNT: AtomicUsize = AtomicUsize::new(0);
    static HDR_LAST_SC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static SLEEP_MODE_CALLS: AtomicUsize = AtomicUsize::new(0);
    static MARKER_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SLEEP_CALLS: AtomicUsize = AtomicUsize::new(0);
    static TIMINGS_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SIGNAL_SEM_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SIGNAL_SEM_HANDLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static SIGNAL_SEM_VALUE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    unsafe extern "C" fn mock_wait(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: u64,
        _: u64,
    ) -> vk::VkResult {
        WAIT_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_wait2(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *const c_void,
    ) -> vk::VkResult {
        WAIT2_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_timing_queue(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: u32,
    ) -> vk::VkResult {
        TIMING_QUEUE_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_timing_props(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *mut vk::VkSwapchainTimingPropertiesEXT,
        _: *mut u64,
    ) -> vk::VkResult {
        TIMING_PROPS_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_time_domains(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *mut vk::VkSwapchainTimeDomainPropertiesEXT,
        _: *mut u64,
    ) -> vk::VkResult {
        TIME_DOMAINS_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_past_timing(
        _: vk::VkDevice,
        _: *const vk::VkPastPresentationTimingInfoEXT,
        _: *mut vk::VkPastPresentationTimingPropertiesEXT,
    ) -> vk::VkResult {
        PAST_TIMING_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_calibrated_khr(
        _: vk::VkDevice,
        _: u32,
        _: *const vk::VkCalibratedTimestampInfoKHR,
        _: *mut u64,
        _: *mut u64,
    ) -> vk::VkResult {
        CALIBRATED_KHR_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_calibrated_ext(
        _: vk::VkDevice,
        _: u32,
        _: *const vk::VkCalibratedTimestampInfoKHR,
        _: *mut u64,
        _: *mut u64,
    ) -> vk::VkResult {
        CALIBRATED_EXT_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_hdr(
        _: vk::VkDevice,
        count: u32,
        scs: *const vk::VkSwapchainKHR,
        _: *const vk::VkHdrMetadataEXT,
    ) {
        HDR_CALLS.fetch_add(1, Ordering::SeqCst);
        HDR_LAST_COUNT.store(count as usize, Ordering::SeqCst);
        if count > 0 && !scs.is_null() {
            HDR_LAST_SC.store(unsafe { *scs }, Ordering::SeqCst);
        }
    }
    unsafe extern "C" fn mock_sleep_mode(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *const c_void,
    ) -> vk::VkResult {
        SLEEP_MODE_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_marker(_: vk::VkDevice, _: vk::VkSwapchainKHR, _: *const c_void) {
        MARKER_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "C" fn mock_sleep(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *mut vk::VkLatencySleepInfoNV,
    ) -> vk::VkResult {
        SLEEP_CALLS.fetch_add(1, Ordering::SeqCst);
        vk::VK_SUBOPTIMAL_KHR
    }
    unsafe extern "C" fn mock_timings(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        info: *mut vk::VkGetLatencyMarkerInfoNV,
    ) {
        TIMINGS_CALLS.fetch_add(1, Ordering::SeqCst);
        if !info.is_null() {
            unsafe { (*info).timing_count = 7 };
        }
    }
    unsafe extern "C" fn mock_signal_sem(
        _: vk::VkDevice,
        info: *const vk::VkSemaphoreSignalInfo,
    ) -> vk::VkResult {
        SIGNAL_SEM_CALLS.fetch_add(1, Ordering::SeqCst);
        if !info.is_null() {
            unsafe {
                assert_eq!((*info).s_type, vk::VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO);
                SIGNAL_SEM_HANDLE.store((*info).semaphore, Ordering::SeqCst);
                SIGNAL_SEM_VALUE.store((*info).value, Ordering::SeqCst);
            }
        }
        vk::VK_SUCCESS
    }

    let mut env = VirtualHookTestGuard::new();
    WAIT_CALLS.store(0, Ordering::SeqCst);
    WAIT2_CALLS.store(0, Ordering::SeqCst);
    TIMING_QUEUE_CALLS.store(0, Ordering::SeqCst);
    TIMING_PROPS_CALLS.store(0, Ordering::SeqCst);
    TIME_DOMAINS_CALLS.store(0, Ordering::SeqCst);
    PAST_TIMING_CALLS.store(0, Ordering::SeqCst);
    CALIBRATED_KHR_CALLS.store(0, Ordering::SeqCst);
    CALIBRATED_EXT_CALLS.store(0, Ordering::SeqCst);
    HDR_CALLS.store(0, Ordering::SeqCst);
    HDR_LAST_COUNT.store(0, Ordering::SeqCst);
    HDR_LAST_SC.store(0, Ordering::SeqCst);
    SLEEP_MODE_CALLS.store(0, Ordering::SeqCst);
    MARKER_CALLS.store(0, Ordering::SeqCst);
    SLEEP_CALLS.store(0, Ordering::SeqCst);
    TIMINGS_CALLS.store(0, Ordering::SeqCst);
    SIGNAL_SEM_CALLS.store(0, Ordering::SeqCst);
    SIGNAL_SEM_HANDLE.store(0, Ordering::SeqCst);
    SIGNAL_SEM_VALUE.store(0, Ordering::SeqCst);

    let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");

    let dispatch_key_val: usize = 0xDEAD_BEEF_6666_0001;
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
        dispatch_key: dispatch_key_val,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: Some(mock_next_create),
        destroy_swapchain: Some(mock_next_destroy),
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        release_swapchain_images_ext: None,
        release_swapchain_images_khr: None,
        wait_for_present_khr: Some(mock_wait),
        wait_for_present2_khr: Some(mock_wait2),
        set_swapchain_present_timing_queue_size_ext: Some(mock_timing_queue),
        get_swapchain_timing_properties_ext: Some(mock_timing_props),
        get_swapchain_time_domain_properties_ext: Some(mock_time_domains),
        get_past_presentation_timing_ext: Some(mock_past_timing),
        get_calibrated_timestamps_khr: Some(mock_calibrated_khr),
        get_calibrated_timestamps_ext: Some(mock_calibrated_ext),
        set_hdr_metadata_ext: Some(mock_hdr),
        set_latency_sleep_mode_nv: Some(mock_sleep_mode),
        set_latency_marker_nv: Some(mock_marker),
        latency_sleep_nv: Some(mock_sleep),
        get_latency_timings_nv: Some(mock_timings),
        signal_semaphore: Some(mock_signal_sem),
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
        inner: Mutex::new(inner),
        pacer: Mutex::new(FramePacer::default()),
    });
    env.register_device(dispatch_key_val, Arc::clone(&state));

    let sc_info = vk::VkSwapchainCreateInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        p_next: ptr::null(),
        flags: 0,
        surface: 0x8888,
        min_image_count: SLOTS as u32,
        image_format: 44,
        image_color_space: 0,
        image_extent: vk::VkExtent2D {
            width: 1280,
            height: 720,
        },
        image_array_layers: 1,
        image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        image_sharing_mode: 0,
        queue_family_index_count: 0,
        p_queue_family_indices: ptr::null(),
        pre_transform: 0,
        composite_alpha: 0,
        present_mode: 0,
        clipped: 1,
        old_swapchain: 0,
    };
    let mut vsc: vk::VkSwapchainKHR = 0;
    assert_eq!(
        unsafe { create_swapchain_khr(fake_dev, &sc_info, ptr::null(), &mut vsc) },
        vk::VK_SUCCESS
    );

    // Virtual swapchain: all 7 hooks short-circuit without calling the ICD,
    // and get_latency_timings_nv zeroes timing_count (and tolerates null).
    assert_eq!(
        unsafe { wait_for_present_khr(fake_dev, vsc, 1, 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        unsafe { wait_for_present2_khr(fake_dev, vsc, ptr::null()) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        unsafe { set_swapchain_present_timing_queue_size_ext(fake_dev, vsc, 4) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        unsafe { set_latency_sleep_mode_nv(fake_dev, vsc, ptr::null()) },
        vk::VK_SUCCESS
    );
    unsafe { set_latency_marker_nv(fake_dev, vsc, ptr::null()) };
    let mut sleep_info = vk::VkLatencySleepInfoNV {
        s_type: 0,
        p_next: ptr::null(),
        signal_semaphore: 0xBEEF,
        value: 99,
    };
    assert_eq!(
        unsafe { latency_sleep_nv(fake_dev, vsc, &mut sleep_info) },
        vk::VK_SUCCESS
    );
    assert_eq!(SIGNAL_SEM_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(SIGNAL_SEM_HANDLE.load(Ordering::SeqCst), 0xBEEF);
    assert_eq!(SIGNAL_SEM_VALUE.load(Ordering::SeqCst), 99);

    let mut timing_props = vk::VkSwapchainTimingPropertiesEXT {
        s_type: 0,
        p_next: ptr::null_mut(),
        refresh_duration: 123,
        refresh_interval: 456,
    };
    let mut counter = 0u64;
    assert_eq!(
        unsafe {
            get_swapchain_timing_properties_ext(fake_dev, vsc, &mut timing_props, &mut counter)
        },
        vk::VK_SUCCESS
    );
    assert_eq!(timing_props.refresh_duration, 0);
    assert_eq!(timing_props.refresh_interval, 0);
    assert_eq!(counter, 1);

    let mut domain_props = vk::VkSwapchainTimeDomainPropertiesEXT {
        s_type: 0,
        p_next: ptr::null_mut(),
        time_domain_count: 5,
        p_time_domains: ptr::null_mut(),
        p_time_domain_ids: ptr::null_mut(),
    };
    counter = 0;
    assert_eq!(
        unsafe {
            get_swapchain_time_domain_properties_ext(fake_dev, vsc, &mut domain_props, &mut counter)
        },
        vk::VK_SUCCESS
    );
    assert_eq!(domain_props.time_domain_count, 0);
    assert_eq!(counter, 1);

    let past_info = vk::VkPastPresentationTimingInfoEXT {
        s_type: 0,
        p_next: ptr::null(),
        flags: 0,
        swapchain: vsc,
    };
    let mut past_props = vk::VkPastPresentationTimingPropertiesEXT {
        s_type: 0,
        p_next: ptr::null_mut(),
        timing_properties_counter: 0,
        time_domains_counter: 0,
        presentation_timing_count: 9,
        p_presentation_timings: ptr::null_mut(),
    };
    assert_eq!(
        unsafe { get_past_presentation_timing_ext(fake_dev, &past_info, &mut past_props) },
        vk::VK_SUCCESS
    );
    assert_eq!(past_props.presentation_timing_count, 0);
    assert_eq!(past_props.timing_properties_counter, 1);

    let cal_sc = vk::VkSwapchainCalibratedTimestampInfoEXT {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT,
        p_next: ptr::null(),
        swapchain: vsc,
        present_stage: 1,
        time_domain_id: 1,
    };
    let cal_info = vk::VkCalibratedTimestampInfoKHR {
        s_type: 0,
        p_next: (&raw const cal_sc).cast(),
        time_domain: 0,
    };
    let mut ts = [77u64];
    let mut max_dev = 0u64;
    assert_eq!(
        unsafe {
            get_calibrated_timestamps_khr(fake_dev, 1, &cal_info, ts.as_mut_ptr(), &mut max_dev)
        },
        vk::VK_SUCCESS
    );
    assert_eq!(ts[0], 0);
    assert_eq!(max_dev, 1);
    assert_eq!(
        unsafe {
            get_calibrated_timestamps_ext(fake_dev, 1, &cal_info, ts.as_mut_ptr(), &mut max_dev)
        },
        vk::VK_SUCCESS
    );

    let hdr_meta = vk::VkHdrMetadataEXT {
        s_type: 0,
        p_next: ptr::null(),
        display_primary_red: vk::VkXYColorEXT { x: 0.0, y: 0.0 },
        display_primary_green: vk::VkXYColorEXT { x: 0.0, y: 0.0 },
        display_primary_blue: vk::VkXYColorEXT { x: 0.0, y: 0.0 },
        white_point: vk::VkXYColorEXT { x: 0.0, y: 0.0 },
        max_luminance: 1000.0,
        min_luminance: 0.01,
        max_content_light_level: 1000.0,
        max_frame_average_light_level: 400.0,
    };
    unsafe { set_hdr_metadata_ext(fake_dev, 1, &vsc, &hdr_meta) };

    let mut timings = vk::VkGetLatencyMarkerInfoNV {
        s_type: 0,
        p_next: ptr::null(),
        timing_count: 42,
        p_timings: ptr::null_mut(),
    };
    unsafe { get_latency_timings_nv(fake_dev, vsc, &mut timings) };
    assert_eq!(timings.timing_count, 0);
    unsafe { get_latency_timings_nv(fake_dev, vsc, ptr::null_mut()) };

    assert_eq!(WAIT_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(WAIT2_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(TIMING_QUEUE_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(TIMING_PROPS_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(TIME_DOMAINS_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(PAST_TIMING_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(CALIBRATED_KHR_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(CALIBRATED_EXT_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(HDR_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(SLEEP_MODE_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(MARKER_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(SLEEP_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(TIMINGS_CALLS.load(Ordering::SeqCst), 0);

    // Real swapchain: all hooks forward to the underlying ICD pointers.
    let real_sc: vk::VkSwapchainKHR = 0x9999;
    assert_eq!(
        unsafe { wait_for_present_khr(fake_dev, real_sc, 1, 0) },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        unsafe { wait_for_present2_khr(fake_dev, real_sc, ptr::null()) },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        unsafe { set_swapchain_present_timing_queue_size_ext(fake_dev, real_sc, 4) },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        unsafe {
            get_swapchain_timing_properties_ext(fake_dev, real_sc, &mut timing_props, &mut counter)
        },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        unsafe {
            get_swapchain_time_domain_properties_ext(
                fake_dev,
                real_sc,
                &mut domain_props,
                &mut counter,
            )
        },
        vk::VK_SUBOPTIMAL_KHR
    );
    let real_past_info = vk::VkPastPresentationTimingInfoEXT {
        s_type: 0,
        p_next: ptr::null(),
        flags: 0,
        swapchain: real_sc,
    };
    assert_eq!(
        unsafe { get_past_presentation_timing_ext(fake_dev, &real_past_info, &mut past_props) },
        vk::VK_SUBOPTIMAL_KHR
    );
    let real_cal_info = vk::VkCalibratedTimestampInfoKHR {
        s_type: 0,
        p_next: ptr::null(),
        time_domain: 0,
    };
    assert_eq!(
        unsafe {
            get_calibrated_timestamps_khr(
                fake_dev,
                1,
                &real_cal_info,
                ts.as_mut_ptr(),
                &mut max_dev,
            )
        },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        unsafe {
            get_calibrated_timestamps_ext(
                fake_dev,
                1,
                &real_cal_info,
                ts.as_mut_ptr(),
                &mut max_dev,
            )
        },
        vk::VK_SUBOPTIMAL_KHR
    );
    // Mixed [virtual, real] HDR metadata forwards only the real swapchain.
    let mixed_scs = [vsc, real_sc];
    let mixed_meta = [hdr_meta, hdr_meta];
    unsafe { set_hdr_metadata_ext(fake_dev, 2, mixed_scs.as_ptr(), mixed_meta.as_ptr()) };
    assert_eq!(HDR_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(HDR_LAST_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(HDR_LAST_SC.load(Ordering::SeqCst), real_sc);

    assert_eq!(
        unsafe { set_latency_sleep_mode_nv(fake_dev, real_sc, ptr::null()) },
        vk::VK_SUBOPTIMAL_KHR
    );
    unsafe { set_latency_marker_nv(fake_dev, real_sc, ptr::null()) };
    assert_eq!(
        unsafe { latency_sleep_nv(fake_dev, real_sc, &mut sleep_info) },
        vk::VK_SUBOPTIMAL_KHR
    );
    unsafe { get_latency_timings_nv(fake_dev, real_sc, &mut timings) };
    assert_eq!(timings.timing_count, 7);

    assert_eq!(WAIT_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(WAIT2_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(TIMING_QUEUE_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(TIMING_PROPS_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(TIME_DOMAINS_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(PAST_TIMING_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(CALIBRATED_KHR_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(CALIBRATED_EXT_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(SLEEP_MODE_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(MARKER_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(SLEEP_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(TIMINGS_CALLS.load(Ordering::SeqCst), 1);

    unsafe { destroy_swapchain_khr(fake_dev, vsc, ptr::null()) };
}

#[test]
fn intercepted_device_proc_gates_optional_swapchain_hooks() {
    use super::dispatch::intercepted_device_proc;

    unsafe extern "C" fn stub_wait(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: u64,
        _: u64,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_wait2(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *const c_void,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_timing_queue(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: u32,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_timing_props(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *mut vk::VkSwapchainTimingPropertiesEXT,
        _: *mut u64,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_time_domains(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *mut vk::VkSwapchainTimeDomainPropertiesEXT,
        _: *mut u64,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_past_timing(
        _: vk::VkDevice,
        _: *const vk::VkPastPresentationTimingInfoEXT,
        _: *mut vk::VkPastPresentationTimingPropertiesEXT,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_calibrated(
        _: vk::VkDevice,
        _: u32,
        _: *const vk::VkCalibratedTimestampInfoKHR,
        _: *mut u64,
        _: *mut u64,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_hdr(
        _: vk::VkDevice,
        _: u32,
        _: *const vk::VkSwapchainKHR,
        _: *const vk::VkHdrMetadataEXT,
    ) {
    }
    unsafe extern "C" fn stub_sleep_mode(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *const c_void,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_marker(_: vk::VkDevice, _: vk::VkSwapchainKHR, _: *const c_void) {}
    unsafe extern "C" fn stub_sleep(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *mut vk::VkLatencySleepInfoNV,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn stub_timings(
        _: vk::VkDevice,
        _: vk::VkSwapchainKHR,
        _: *mut vk::VkGetLatencyMarkerInfoNV,
    ) {
    }

    let hooks = [
        c"vkWaitForPresentKHR",
        c"vkWaitForPresent2KHR",
        c"vkSetSwapchainPresentTimingQueueSizeEXT",
        c"vkGetSwapchainTimingPropertiesEXT",
        c"vkGetSwapchainTimeDomainPropertiesEXT",
        c"vkGetPastPresentationTimingEXT",
        c"vkGetCalibratedTimestampsKHR",
        c"vkGetCalibratedTimestampsEXT",
        c"vkSetHdrMetadataEXT",
        c"vkSetLatencySleepModeNV",
        c"vkSetLatencyMarkerNV",
        c"vkLatencySleepNV",
        c"vkGetLatencyTimingsNV",
    ];

    let empty_state = make_submit_test_device(0x1000, 0x1000);
    for name in hooks {
        assert!(
            intercepted_device_proc(name, false, None).is_none(),
            "{name:?} must not be intercepted when capture is disabled"
        );
        assert!(
            intercepted_device_proc(name, true, None).is_some(),
            "{name:?} must be returned when state is None (instance-level lookup)"
        );
        assert!(
            intercepted_device_proc(name, true, Some(&empty_state)).is_none(),
            "{name:?} must be gated off when ICD did not expose it"
        );
    }

    let populated_state = DeviceState {
        device_handle: 0x2000,
        dispatch_key: 0x2000,
        next_gdpa: mock_gdpa,
        destroy_device: None,
        get_device_queue: None,
        get_device_queue2: None,
        create_swapchain: None,
        destroy_swapchain: None,
        get_swapchain_images: None,
        acquire_next_image: None,
        acquire_next_image2: None,
        release_swapchain_images_ext: None,
        release_swapchain_images_khr: None,
        wait_for_present_khr: Some(stub_wait),
        wait_for_present2_khr: Some(stub_wait2),
        set_swapchain_present_timing_queue_size_ext: Some(stub_timing_queue),
        get_swapchain_timing_properties_ext: Some(stub_timing_props),
        get_swapchain_time_domain_properties_ext: Some(stub_time_domains),
        get_past_presentation_timing_ext: Some(stub_past_timing),
        get_calibrated_timestamps_khr: Some(stub_calibrated),
        get_calibrated_timestamps_ext: Some(stub_calibrated),
        set_hdr_metadata_ext: Some(stub_hdr),
        set_latency_sleep_mode_nv: Some(stub_sleep_mode),
        set_latency_marker_nv: Some(stub_marker),
        latency_sleep_nv: Some(stub_sleep),
        get_latency_timings_nv: Some(stub_timings),
        signal_semaphore: None,
        queue_present: None,
        queue_submit: None,
        queue_submit2: None,
        queue_submit2_khr: None,
        capture_funcs: None,
        mem_props: vk::VkPhysicalDeviceMemoryProperties::default(),
        local_mods: None,
        has_drm_modifier: false,
        has_external_fence_fd: false,
        capture_enabled: true,
        virtual_swapchain_enabled: true,
        has_virtual_swapchain: AtomicBool::new(false),
        client_connect_lock: Mutex::new(()),
        inner: Mutex::new(DeviceInner {
            queue_families: HashMap::new(),
            default_queue: None,
            swapchains: HashMap::new(),
            surface_force_linear: HashMap::new(),
            client: None,
            client_attempted: true,
            next_generation: 1,
            next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
        }),
        pacer: Mutex::new(FramePacer::default()),
    };
    for name in hooks {
        assert!(
            intercepted_device_proc(name, true, Some(&populated_state)).is_some(),
            "{name:?} must be intercepted when ICD exposes it"
        );
    }
}

#[test]
fn resolve_instance_device_proc_gates_unsupported_optional_extensions() {
    use super::dispatch::{intercepted_device_proc, resolve_instance_device_proc};

    unsafe extern "C" fn downstream_stub() {}

    unsafe extern "C" fn mock_gipa(
        _instance: vk::VkInstance,
        p_name: *const std::ffi::c_char,
    ) -> vk::PfnVkVoidFunction {
        let name = unsafe { std::ffi::CStr::from_ptr(p_name) };
        if matches!(
            name.to_bytes(),
            b"vkGetDeviceProcAddr"
                | b"vkCreateSwapchainKHR"
                | b"vkQueuePresentKHR"
                | b"vkWaitForPresentKHR"
                | b"vkCmdDraw"
        ) {
            Some(downstream_stub)
        } else {
            None
        }
    }

    let inst = 0x1000usize as vk::VkInstance;
    let stub_addr = downstream_stub as *const () as usize;

    // Unsupported optional extensions must return None instead of a non-NULL trampoline.
    for unsupported in [
        c"vkSetLatencySleepModeNV",
        c"vkWaitForPresent2KHR",
        c"vkSetHdrMetadataEXT",
        c"vkReleaseSwapchainImagesEXT",
    ] {
        let resolved = unsafe {
            resolve_instance_device_proc(inst, unsupported.as_ptr(), unsupported, true, mock_gipa)
        };
        assert!(
            resolved.is_none(),
            "{unsupported:?} must return None when next_gipa returns None"
        );
    }

    // Supported intercepted procs return PeerParty's hook when capture is enabled.
    for supported in [
        c"vkGetDeviceProcAddr",
        c"vkCreateSwapchainKHR",
        c"vkQueuePresentKHR",
        c"vkWaitForPresentKHR",
    ] {
        let resolved = unsafe {
            resolve_instance_device_proc(inst, supported.as_ptr(), supported, true, mock_gipa)
        };
        let expected = intercepted_device_proc(supported, true, None);
        assert_eq!(
            resolved.map(|f| f as usize),
            expected.map(|f| f as usize),
            "{supported:?} must return PeerParty hook when next_gipa exposes it"
        );
        assert_ne!(resolved.map(|f| f as usize), Some(stub_addr));
    }

    // Non-intercepted supported procs pass through to next_gipa.
    let cmd_draw = unsafe {
        resolve_instance_device_proc(inst, c"vkCmdDraw".as_ptr(), c"vkCmdDraw", true, mock_gipa)
    };
    assert_eq!(cmd_draw.map(|f| f as usize), Some(stub_addr));

    // When capture is disabled, capture-only swapchain hooks pass through to next_gipa.
    let passthrough = unsafe {
        resolve_instance_device_proc(
            inst,
            c"vkQueuePresentKHR".as_ptr(),
            c"vkQueuePresentKHR",
            false,
            mock_gipa,
        )
    };
    assert_eq!(passthrough.map(|f| f as usize), Some(stub_addr));
}
