use std::ffi::{c_char, c_int};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::dmabuf::{DmabufMsg, DmabufRelease, DmabufSurfaceReject};

use crate::ipc::send_msg_with_fds;
use crate::virtual_swapchain::VIRTUAL_SWAPCHAIN_HANDLE_BASE;

use super::lifecycle::{destroy_device, get_device_queue, get_device_queue2};
use super::swapchain::*;
use super::*;

#[path = "virtual_hook_tests_ext.rs"]
mod ext;
#[path = "virtual_hook_tests_multi.rs"]
mod multi;
#[path = "virtual_hook_tests_queue.rs"]
mod queue;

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
    // SAFETY: Test mock caller passes valid `info` and writable `out` pointers.
    MOCK_STATE
        .next_create_old_sc
        .store(unsafe { (*info).old_swapchain } as usize, Ordering::SeqCst);
    // SAFETY: `out` is a valid writable output pointer.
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
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_image(_: vk::VkDevice, _: vk::VkImage, _: *const c_void) {}
unsafe extern "C" fn mock_get_reqs(
    _: vk::VkDevice,
    _: vk::VkImage,
    out: *mut vk::VkMemoryRequirements,
) {
    // SAFETY: Test mock caller passes a valid writable output pointer.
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
    // SAFETY: Test mock caller passes a valid writable output pointer.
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
    // SAFETY: Test mock caller passes a valid writable output pointer.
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
    // SAFETY: `fds` is a valid two-element buffer for `pipe`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return vk::VK_ERROR_INITIALIZATION_FAILED;
    }
    // SAFETY: Closing the unused write end and returning the valid read end via `out`.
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
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_pool(_: vk::VkDevice, _: vk::VkCommandPool, _: *const c_void) {}
unsafe extern "C" fn mock_alloc_cmds(
    _: vk::VkDevice,
    info: *const vk::VkCommandBufferAllocateInfo,
    out: *mut vk::VkCommandBuffer,
) -> vk::VkResult {
    // SAFETY: Test mock caller passes a valid `info` and writable `out` buffer of length `count`.
    let count = unsafe { (*info).command_buffer_count } as usize;
    for i in 0..count {
        // SAFETY: `out` has capacity for `count` command buffer handles.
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
    // SAFETY: Test mock caller passes a valid writable output pointer.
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
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *out = -1 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_create_sem(
    _: vk::VkDevice,
    _: *const vk::VkSemaphoreCreateInfo,
    _: *const c_void,
    out: *mut vk::VkSemaphore,
) -> vk::VkResult {
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_sem(_: vk::VkDevice, _: vk::VkSemaphore, _: *const c_void) {}
unsafe extern "C" fn mock_device_wait_idle(_: vk::VkDevice) -> vk::VkResult {
    vk::VK_SUCCESS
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
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *p_queue = MOCK_STATE.queue_out_1.load(Ordering::SeqCst) as vk::VkQueue };
}

unsafe extern "C" fn mock_get_device_queue2(
    _: vk::VkDevice,
    _: *const vk::VkDeviceQueueInfo2,
    p_queue: *mut vk::VkQueue,
) {
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *p_queue = MOCK_STATE.queue_out_2.load(Ordering::SeqCst) as vk::VkQueue };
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

fn make_full_mock_device(
    fake_dev: vk::VkDevice,
    dispatch_key: usize,
    mem_props: vk::VkPhysicalDeviceMemoryProperties,
    inner: DeviceInner,
) -> Arc<DeviceState> {
    Arc::new(DeviceState {
        device_handle: fake_dev as usize,
        dispatch_key,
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
        pace_ring: OnceLock::new(),
        pace_active: AtomicBool::new(false),
    })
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
            client_attempted: false,
            next_generation: 1,
            next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
        }),
        pacer: Mutex::new(FramePacer::default()),
        pace_ring: OnceLock::new(),
        pace_active: AtomicBool::new(false),
    })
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

    let state = make_full_mock_device(fake_dev, dispatch_key_val, mem_props, inner);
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
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc) },
        vk::VK_SUCCESS
    );
    assert_eq!(sc, VIRTUAL_SWAPCHAIN_HANDLE_BASE);

    // vkGetSwapchainImagesKHR returns SLOTS images.
    let mut count = 0u32;
    assert_eq!(
        // SAFETY: Calling get_swapchain_images hook with valid mock device and writable count.
        unsafe { get_swapchain_images_khr(fake_dev, sc, &mut count, ptr::null_mut()) },
        vk::VK_SUCCESS
    );
    assert_eq!(count as usize, SLOTS);

    // Acquire & present all SLOTS slots via vkAcquireNextImageKHR / vkAcquireNextImage2KHR.
    for expected in 0..SLOTS as u32 {
        let mut idx = u32::MAX;
        if expected % 2 == 0 {
            assert_eq!(
                // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
                // SAFETY: Calling acquire2 hook with valid mock device, info, and output pointer.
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
            // SAFETY: Calling present hook with valid mock queue and present info.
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
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
        unsafe { acquire_next_image_khr(fake_dev, sc, 0, 0, 0, &mut idx) },
        vk::VK_NOT_READY
    );
    assert_eq!(
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &fallback_info, ptr::null(), &mut real_sc) },
        vk::VK_SUCCESS
    );
    assert_eq!(real_sc, 0x9999);
    assert_eq!(env.next_create_old_sc(), 0);

    // Destroying virtual swapchain must NOT call next_destroy.
    // SAFETY: Destroying mock swapchain created in this test.
    unsafe { destroy_swapchain_khr(fake_dev, sc, ptr::null()) };
    assert_eq!(env.next_destroy_calls(), 0);
    assert!(!state.has_virtual_swapchain.load(Ordering::Acquire));
}

#[test]
fn real_swapchain_pending_events_buffered_during_checkout() {
    let (host_stream, layer_stream) = UnixStream::pair().expect("socketpair");
    layer_stream.set_nonblocking(true).expect("nonblocking");
    let client = DmabufClient::from_stream(layer_stream);

    let sc: vk::VkSwapchainKHR = 0xCAFE;
    let mut entry = RealSwapchainEntry::new(
        SwapchainMeta {
            width: 64,
            height: 64,
            vk_format: vk::VK_FORMAT_B8G8R8A8_UNORM,
            color_space: 0,
            images: vec![0x1001],
        },
        false,
    );
    entry.in_flight_generation = Some(7);

    let mut inner = DeviceInner {
        queue_families: HashMap::new(),
        default_queue: None,
        swapchains: HashMap::from([(sc, SwapchainEntry::Real(entry))]),
        surface_force_linear: HashMap::new(),
        client: Some(client),
        client_attempted: true,
        next_generation: 8,
        next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
    };

    // Release for matching generation (slot 2) + non-matching gen (99).
    // (Wire decode rejects slot >= frame_ring::SLOTS; test record_pending_release bounds directly below.)
    for (generation, slot) in [(7, 2), (99, 1)] {
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::Release(DmabufRelease { generation, slot }).encode(),
            &[],
        )
        .expect("send release");
    }
    send_msg_with_fds(
        host_stream.as_raw_fd(),
        &DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 7,
            force_linear: true,
        })
        .encode(),
        &[],
    )
    .expect("send reject");

    assert!(drain_all_device_messages(&mut inner));
    let Some(SwapchainEntry::Real(real)) = inner.swapchains.get_mut(&sc) else {
        panic!("expected real swapchain entry");
    };
    real.record_pending_release(9);
    assert_eq!(real.pending_release_mask, 1u8 << 2);
    assert!(real.pending_force_linear);

    real.clear_checkout();
    assert!(!real.capture_in_flight);
    assert_eq!(real.in_flight_generation, None);
    assert_eq!(real.pending_release_mask, 0);
    assert!(!real.pending_force_linear);
}

#[test]
fn real_swapchain_checkout_skips_when_already_in_flight() {
    let (_host_stream, layer_stream) = UnixStream::pair().expect("socketpair");
    layer_stream.set_nonblocking(true).expect("nonblocking");
    let client = DmabufClient::from_stream(layer_stream);

    let sc: vk::VkSwapchainKHR = 0xBEEF;
    let mut entry = RealSwapchainEntry::new(
        SwapchainMeta {
            width: 64,
            height: 64,
            vk_format: vk::VK_FORMAT_B8G8R8A8_UNORM,
            color_space: 0,
            images: vec![0x2001],
        },
        false,
    );
    entry.capture_in_flight = true;
    entry.in_flight_generation = Some(3);

    let mut inner = DeviceInner {
        queue_families: HashMap::new(),
        default_queue: None,
        swapchains: HashMap::from([(sc, SwapchainEntry::Real(entry))]),
        surface_force_linear: HashMap::new(),
        client: Some(client),
        client_attempted: true,
        next_generation: 4,
        next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
    };

    // A second thread arriving while init is in flight must bail out without allocating a new gen.
    let checkout = checkout_real_swapchain_locked(&mut inner, (sc, 0));
    assert!(matches!(checkout, RealCheckout::Done(_)));
    assert_eq!(inner.next_generation, 4);
}

#[test]
fn commit_frame_submit_applies_pending_events_before_busy_and_keeps_semaphore() {
    use crate::capture::CaptureFrameSubmit;
    use peerparty_vk_proto::dmabuf::DmabufFrame;

    let (_host_stream, layer_stream) = UnixStream::pair().expect("socketpair");
    layer_stream.set_nonblocking(true).expect("nonblocking");
    let client = DmabufClient::from_stream(layer_stream);

    let sc: vk::VkSwapchainKHR = 0xD00D;
    let mut entry = RealSwapchainEntry::new(
        SwapchainMeta {
            width: 64,
            height: 64,
            vk_format: vk::VK_FORMAT_B8G8R8A8_UNORM,
            color_space: 0,
            images: vec![0x3001],
        },
        false,
    );
    entry.in_flight_generation = Some(5);
    entry.record_pending_release(1);

    let mut inner = DeviceInner {
        queue_families: HashMap::new(),
        default_queue: None,
        swapchains: HashMap::from([(sc, SwapchainEntry::Real(entry))]),
        surface_force_linear: HashMap::new(),
        client: Some(client),
        client_attempted: true,
        next_generation: 6,
        next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
    };

    let mut cap = SwapchainCapture::dummy_for_test(5);
    let submit = CaptureFrameSubmit {
        done_semaphore: 0xABCD,
        slot_idx: 1,
        sync_fd: -1,
        has_sync_fd: false,
        frame_msg: DmabufMsg::Frame(DmabufFrame {
            generation: 5,
            slot: 1,
            has_sync_fd: false,
            seq: 0,
        }),
    };

    // Pending release for slot 1 arrived before the new frame was sent, so slot 1 must stay busy.
    assert_eq!(
        commit_frame_submit_locked(&mut inner, sc, &mut cap, Some(&submit)),
        Some(0xABCD)
    );
    assert!(cap.is_slot_host_busy(1));

    // Even after IPC disconnects mid-frame, the submitted copy already consumed app wait
    // semaphores, so `done_semaphore` must still be returned to `vkQueuePresentKHR`.
    inner.client = None;
    assert_eq!(
        commit_frame_submit_locked(&mut inner, sc, &mut cap, Some(&submit)),
        Some(0xABCD)
    );

    // Same when the swapchain entry was concurrently removed.
    inner.swapchains.remove(&sc);
    assert_eq!(
        commit_frame_submit_locked(&mut inner, sc, &mut cap, Some(&submit)),
        Some(0xABCD)
    );
}

#[test]
fn merge_present_fence_result_propagates_fence_submit_error() {
    assert_eq!(
        super::swapchain::merge_present_fence_result(vk::VK_SUCCESS, vk::VK_SUCCESS),
        vk::VK_SUCCESS
    );
    assert_eq!(
        super::swapchain::merge_present_fence_result(vk::VK_ERROR_OUT_OF_DATE_KHR, vk::VK_SUCCESS),
        vk::VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(
        super::swapchain::merge_present_fence_result(
            vk::VK_SUCCESS,
            vk::VK_ERROR_INITIALIZATION_FAILED
        ),
        vk::VK_ERROR_INITIALIZATION_FAILED
    );
    assert_eq!(
        super::swapchain::merge_present_fence_result(
            vk::VK_ERROR_OUT_OF_DATE_KHR,
            vk::VK_ERROR_INITIALIZATION_FAILED
        ),
        vk::VK_ERROR_INITIALIZATION_FAILED
    );
}

#[test]
fn acquire_poll_timeout_ms_raises_cap_only_when_wait_fds_present() {
    use super::swapchain::acquire_poll_timeout_ms;
    use std::time::{Duration, Instant};

    let now = Instant::now();
    let far = Some(now + Duration::from_millis(200));
    let short = Some(now + Duration::from_millis(12));
    let expired = Some(now);

    assert_eq!(acquire_poll_timeout_ms(far, now, 1), Some(50));
    assert_eq!(acquire_poll_timeout_ms(None, now, 2), Some(50));
    assert_eq!(acquire_poll_timeout_ms(short, now, 1), Some(12));
    assert_eq!(acquire_poll_timeout_ms(expired, now, 1), None);

    assert_eq!(acquire_poll_timeout_ms(far, now, 0), Some(5));
    assert_eq!(acquire_poll_timeout_ms(None, now, 0), Some(5));
    assert_eq!(acquire_poll_timeout_ms(short, now, 0), Some(5));
    assert_eq!(acquire_poll_timeout_ms(expired, now, 0), None);
}
