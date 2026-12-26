use super::*;
use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::vk_swapchain::is_virtual_swapchain_enabled_val;
use std::cell::Cell;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_LINEAR, DmabufFormatModifiers, DmabufHostCaps, DmabufRelease,
    DmabufSurfaceReject,
};

use crate::ipc::send_msg_with_fds;

#[derive(Clone, Copy)]
struct MockVkState {
    copy_calls: usize,
    barrier_calls: usize,
    submit_calls: usize,
    next_handle: usize,
    last_src_qf: u32,
}

impl MockVkState {
    const fn fresh() -> Self {
        Self {
            copy_calls: 0,
            barrier_calls: 0,
            submit_calls: 0,
            next_handle: 100,
            last_src_qf: 0x1234_5678,
        }
    }
}

thread_local! {
    static MOCK_VK: Cell<MockVkState> = const { Cell::new(MockVkState::fresh()) };
}

/// RAII guard scoping fresh thread-local Vulkan mock counters/handles to the
/// current test and restoring prior state on drop (including across panics).
#[must_use = "dropping the guard immediately restores the previous thread-local mock state"]
struct MockVkGuard {
    prev: MockVkState,
    _not_send: PhantomData<*const ()>,
}

impl MockVkGuard {
    fn new() -> Self {
        let prev = MOCK_VK.with(|slot| slot.replace(MockVkState::fresh()));
        Self {
            prev,
            _not_send: PhantomData,
        }
    }

    fn copy_calls(&self) -> usize {
        MOCK_VK.with(|slot| slot.get().copy_calls)
    }

    fn barrier_calls(&self) -> usize {
        MOCK_VK.with(|slot| slot.get().barrier_calls)
    }

    fn submit_calls(&self) -> usize {
        MOCK_VK.with(|slot| slot.get().submit_calls)
    }

    fn last_src_qf(&self) -> u32 {
        MOCK_VK.with(|slot| slot.get().last_src_qf)
    }
}

impl Drop for MockVkGuard {
    fn drop(&mut self) {
        let _ = MOCK_VK.try_with(|slot| slot.set(self.prev));
    }
}

fn alloc_mock_handle() -> usize {
    MOCK_VK.with(|slot| {
        let mut state = slot.get();
        let handle = state.next_handle;
        state.next_handle += 1;
        slot.set(state);
        handle
    })
}

unsafe extern "C" fn mock_create_image(
    _: vk::VkDevice,
    _: *const vk::VkImageCreateInfo,
    _: *const c_void,
    out: *mut vk::VkImage,
) -> vk::VkResult {
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *out = alloc_mock_handle() as u64 };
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
    unsafe { *out = alloc_mock_handle() as u64 };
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
    unsafe { *out = alloc_mock_handle() as u64 };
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
            *out.add(i) = alloc_mock_handle() as vk::VkCommandBuffer;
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
    count: u32,
    barriers: *const vk::VkImageMemoryBarrier,
) {
    MOCK_VK.with(|slot| {
        let mut state = slot.get();
        state.barrier_calls += 1;
        if count > 0 && !barriers.is_null() {
            // SAFETY: Caller passes at least `count` initialized barriers when `barriers` is non-null.
            state.last_src_qf = unsafe { (*barriers).src_queue_family_index };
        }
        slot.set(state);
    });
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
    MOCK_VK.with(|slot| {
        let mut state = slot.get();
        state.copy_calls += 1;
        slot.set(state);
    });
}
unsafe extern "C" fn mock_queue_submit(
    _: vk::VkQueue,
    _: u32,
    _: *const vk::VkSubmitInfo,
    _: vk::VkFence,
) -> vk::VkResult {
    MOCK_VK.with(|slot| {
        let mut state = slot.get();
        state.submit_calls += 1;
        slot.set(state);
    });
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_create_fence(
    _: vk::VkDevice,
    _: *const vk::VkFenceCreateInfo,
    _: *const c_void,
    out: *mut vk::VkFence,
) -> vk::VkResult {
    // SAFETY: Test mock caller passes a valid writable output pointer.
    unsafe { *out = alloc_mock_handle() as u64 };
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
    // -1 means already signaled per VK_KHR_external_fence_fd spec.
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
    unsafe { *out = alloc_mock_handle() as u64 };
    vk::VK_SUCCESS
}
unsafe extern "C" fn mock_destroy_sem(_: vk::VkDevice, _: vk::VkSemaphore, _: *const c_void) {}
unsafe extern "C" fn mock_device_wait_idle(_: vk::VkDevice) -> vk::VkResult {
    vk::VK_SUCCESS
}

fn mock_funcs() -> CaptureFuncs {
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

fn mock_mem_props() -> vk::VkPhysicalDeviceMemoryProperties {
    let mut props = vk::VkPhysicalDeviceMemoryProperties {
        memory_type_count: 1,
        ..Default::default()
    };
    props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
    props
}

fn sample_create_info() -> vk::VkSwapchainCreateInfoKHR {
    vk::VkSwapchainCreateInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        p_next: ptr::null(),
        flags: 0,
        surface: 0x1234,
        min_image_count: 3,
        image_format: 44, // B8G8R8A8_UNORM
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
    }
}

#[test]
fn eligibility_checks_formats_layers_flags_and_kill_switch() {
    assert!(is_virtual_swapchain_enabled_val(None));
    assert!(is_virtual_swapchain_enabled_val(Some("")));
    assert!(is_virtual_swapchain_enabled_val(Some("1")));
    assert!(is_virtual_swapchain_enabled_val(Some("true")));
    assert!(!is_virtual_swapchain_enabled_val(Some("0")));
    assert!(!is_virtual_swapchain_enabled_val(Some(" 0 ")));
    assert!(!is_virtual_swapchain_enabled_val(Some("off")));
    assert!(!is_virtual_swapchain_enabled_val(Some("FALSE")));

    let base = sample_create_info();
    assert!(is_virtual_swapchain_eligible(&base));

    // MUTABLE_FORMAT is allowed.
    let mut mutable = base;
    mutable.flags = vk::VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR;
    assert!(is_virtual_swapchain_eligible(&mutable));

    // PROTECTED and SPLIT_INSTANCE_BIND_REGIONS are rejected.
    let mut protected = base;
    protected.flags = vk::VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR;
    assert!(!is_virtual_swapchain_eligible(&protected));

    let mut split = base;
    split.flags = vk::VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR;
    assert!(!is_virtual_swapchain_eligible(&split));

    // Unsupported format, array layers != 1, min_image_count > SLOTS, zero extent/usage rejected.
    let mut bad_fmt = base;
    bad_fmt.image_format = 9999;
    assert!(!is_virtual_swapchain_eligible(&bad_fmt));

    let mut stereo = base;
    stereo.image_array_layers = 2;
    assert!(!is_virtual_swapchain_eligible(&stereo));

    let mut too_many = base;
    too_many.min_image_count = (SLOTS as u32) + 1;
    assert!(!is_virtual_swapchain_eligible(&too_many));

    let mut zero_ext = base;
    zero_ext.image_extent.width = 0;
    assert!(!is_virtual_swapchain_eligible(&zero_ext));

    let mut concurrent_bad = base;
    concurrent_bad.image_sharing_mode = vk::VK_SHARING_MODE_CONCURRENT;
    assert!(!is_virtual_swapchain_eligible(&concurrent_bad));

    let qf = [0u32, 1u32];
    let mut concurrent_ok = base;
    concurrent_ok.image_sharing_mode = vk::VK_SHARING_MODE_CONCURRENT;
    concurrent_ok.queue_family_index_count = 2;
    concurrent_ok.p_queue_family_indices = qf.as_ptr();
    assert!(is_virtual_swapchain_eligible(&concurrent_ok));
}

#[test]
fn get_swapchain_images_follows_vulkan_count_array_and_incomplete_semantics() {
    let _mock = MockVkGuard::new();
    let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    let mut client = DmabufClient::from_stream(client_stream);
    let funcs = mock_funcs();
    let mem_props = mock_mem_props();
    let info = sample_create_info();
    let dev = 0x1000 as vk::VkDevice;

    // SAFETY: Using consistent mock Vulkan dispatch table and valid local structs.
    let mut vsc = unsafe {
        VirtualSwapchain::new(
            VirtualSwapchainCreate {
                device: dev,
                funcs: &funcs,
                mem_props: &mem_props,
                orig: &info,
                generation: 1,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                local_mods: None,
                force_linear: false,
            },
            &mut client,
        )
    }
    .expect("virtual swapchain created");

    // Null count pointer fails cleanly.
    assert_eq!(
        // SAFETY: Testing explicit null handling of `get_swapchain_images`.
        unsafe { vsc.get_swapchain_images(ptr::null_mut(), ptr::null_mut()) },
        vk::VK_ERROR_INITIALIZATION_FAILED
    );

    // Query count.
    let mut count = 0u32;
    assert_eq!(
        // SAFETY: `count` is writable and `p_images` is null for count query.
        unsafe { vsc.get_swapchain_images(&mut count, ptr::null_mut()) },
        vk::VK_SUCCESS
    );
    assert_eq!(count as usize, SLOTS);

    // Partial buffer returns VK_INCOMPLETE and writes only capacity items.
    let mut partial = [0u64; 2];
    let mut partial_count = 2u32;
    assert_eq!(
        // SAFETY: `partial` has capacity for `partial_count` handles.
        unsafe { vsc.get_swapchain_images(&mut partial_count, partial.as_mut_ptr()) },
        vk::VK_INCOMPLETE
    );
    assert_eq!(partial_count, 2);
    assert_ne!(partial[0], 0);
    assert_ne!(partial[1], 0);

    // Full buffer returns VK_SUCCESS and matching handles.
    let mut full = [0u64; SLOTS + 1];
    let mut full_count = (SLOTS + 1) as u32;
    assert_eq!(
        // SAFETY: `full` has capacity for `full_count` handles.
        unsafe { vsc.get_swapchain_images(&mut full_count, full.as_mut_ptr()) },
        vk::VK_SUCCESS
    );
    assert_eq!(full_count as usize, SLOTS);
    assert_eq!(full[0], partial[0]);
    assert_eq!(full[1], partial[1]);
    assert_ne!(full[2], 0);

    // SAFETY: Destroying mock swapchain with matching mock funcs.
    unsafe { vsc.destroy(dev, &funcs) };
}

#[test]
fn acquire_rotation_host_busy_release_and_surface_reject_out_of_date() {
    let mock = MockVkGuard::new();
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    let mut client = DmabufClient::from_stream(client_stream);
    let funcs = mock_funcs();
    let mem_props = mock_mem_props();
    let info = sample_create_info();
    let dev = 0x1000 as vk::VkDevice;
    let queue = 0x2000 as vk::VkQueue;

    // SAFETY: Using consistent mock Vulkan dispatch table and valid local structs.
    let mut vsc = unsafe {
        VirtualSwapchain::new(
            VirtualSwapchainCreate {
                device: dev,
                funcs: &funcs,
                mem_props: &mem_props,
                orig: &info,
                generation: 7,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                local_mods: None,
                force_linear: false,
            },
            &mut client,
        )
    }
    .expect("virtual swapchain created");

    // Acquire and present all SLOTS slots: rotates 0 -> 1 -> 2, each marked host_busy.
    for expected_idx in 0..SLOTS {
        assert_eq!(vsc.drain_messages(None, &mut client), DrainOutcome::Ok);
        let idx = vsc.try_acquire_slot(dev, &funcs).expect("slot free");
        assert_eq!(idx, expected_idx);

        // SAFETY: Using matching mock device, queue, and funcs.
        let (prep, retired) = unsafe { vsc.prepare_present(dev, &funcs, idx, 0, queue) };
        assert!(retired.is_empty());
        let prep = prep.expect("prep");
        // SAFETY: Using matching mock device, queue, and funcs with zero wait semaphores.
        let submit_res =
            unsafe { record_and_submit_present(dev, queue, &funcs, &prep, ptr::null(), 0, false) };
        assert!(submit_res.is_some());
        vsc.finish_present(idx, submit_res, &mut client);
    }

    // Verify zero-copy present: NO vkCmdCopyImage, exactly SLOTS barriers & submits.
    assert_eq!(mock.copy_calls(), 0);
    assert_eq!(mock.barrier_calls(), SLOTS);
    assert_eq!(mock.submit_calls(), SLOTS);

    // All slots are now host_busy -> acquire returns None.
    assert!(vsc.try_acquire_slot(dev, &funcs).is_none());

    // Host sends Release for slot 1 -> slot 1 becomes acquirable immediately.
    let rel = DmabufMsg::Release(DmabufRelease {
        generation: 7,
        slot: 1,
    })
    .encode();
    send_msg_with_fds(host_stream.as_raw_fd(), &rel, &[]).expect("send release");
    assert_eq!(vsc.drain_messages(None, &mut client), DrainOutcome::Ok);
    assert_eq!(vsc.try_acquire_slot(dev, &funcs), Some(1));

    // Host sends SurfaceReject(force_linear: true) -> OutOfDate { force_linear: true }.
    let rej = DmabufMsg::SurfaceReject(DmabufSurfaceReject {
        generation: 7,
        force_linear: true,
    })
    .encode();
    send_msg_with_fds(host_stream.as_raw_fd(), &rej, &[]).expect("send reject");
    assert_eq!(
        vsc.drain_messages(None, &mut client),
        DrainOutcome::OutOfDate { force_linear: true }
    );
    assert!(vsc.force_linear());

    // SAFETY: Destroying mock swapchain with matching mock funcs.
    unsafe { vsc.destroy(dev, &funcs) };
}

#[test]
fn late_host_caps_marks_linear_virtual_swapchain_suboptimal() {
    let _mock = MockVkGuard::new();
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    let mut client = DmabufClient::from_stream(client_stream);
    let mut funcs = mock_funcs();
    unsafe extern "C" fn mock_get_mod(
        _: vk::VkDevice,
        _: vk::VkImage,
        out: *mut vk::VkImageDrmFormatModifierPropertiesEXT,
    ) -> vk::VkResult {
        // SAFETY: Test mock caller passes a valid writable output pointer.
        unsafe { (*out).drm_format_modifier = DRM_FORMAT_MOD_LINEAR };
        vk::VK_SUCCESS
    }
    funcs.get_image_drm_format_modifier_properties = Some(mock_get_mod);
    let mem_props = mock_mem_props();
    let info = sample_create_info();
    let dev = 0x1000 as vk::VkDevice;

    let local = LocalModifierSupport {
        device_uuid: [0x11; 16],
        driver_uuid: [0x22; 16],
        formats: vec![(
            44,
            vec![(DRM_FORMAT_MOD_LINEAR, 1), (0x0200_0000_0000_0001, 1)],
        )],
    };

    // SAFETY: Using consistent mock Vulkan dispatch table and valid local structs.
    let mut vsc = unsafe {
        VirtualSwapchain::new(
            VirtualSwapchainCreate {
                device: dev,
                funcs: &funcs,
                mem_props: &mem_props,
                orig: &info,
                generation: 9,
                has_drm_modifier: true,
                has_external_fence_fd: true,
                local_mods: Some(&local),
                force_linear: false,
            },
            &mut client,
        )
    }
    .expect("virtual swapchain created");
    assert!(!vsc.is_suboptimal());

    let caps = DmabufHostCaps {
        device_uuid: [0x11; 16],
        driver_uuid: [0x22; 16],
        supports_modifiers: true,
        formats: vec![DmabufFormatModifiers {
            vk_format: 44,
            modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
        }],
    };
    send_msg_with_fds(
        host_stream.as_raw_fd(),
        &DmabufMsg::HostCaps(caps).encode(),
        &[],
    )
    .expect("send host caps");
    assert_eq!(
        vsc.drain_messages(Some(&local), &mut client),
        DrainOutcome::Ok
    );
    assert!(vsc.is_suboptimal());

    // SAFETY: Destroying mock swapchain with matching mock funcs.
    unsafe { vsc.destroy(dev, &funcs) };
}

#[test]
fn concurrent_sharing_mode_uses_queue_family_ignored_in_release_barrier() {
    let mock = MockVkGuard::new();
    let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    let mut client = DmabufClient::from_stream(client_stream);
    let funcs = mock_funcs();
    let mem_props = mock_mem_props();
    let dev = 0x1000 as vk::VkDevice;
    let queue = 0x2000 as vk::VkQueue;

    let qf = [0u32, 2u32];
    let mut info = sample_create_info();
    info.image_sharing_mode = vk::VK_SHARING_MODE_CONCURRENT;
    info.queue_family_index_count = qf.len() as u32;
    info.p_queue_family_indices = qf.as_ptr();

    // SAFETY: Using consistent mock Vulkan dispatch table and valid local structs.
    let mut vsc = unsafe {
        VirtualSwapchain::new(
            VirtualSwapchainCreate {
                device: dev,
                funcs: &funcs,
                mem_props: &mem_props,
                orig: &info,
                generation: 11,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                local_mods: None,
                force_linear: false,
            },
            &mut client,
        )
    }
    .expect("concurrent virtual swapchain created");

    let idx = vsc.try_acquire_slot(dev, &funcs).expect("slot");
    // SAFETY: Using matching mock device, queue, and funcs.
    let (prep, retired) = unsafe { vsc.prepare_present(dev, &funcs, idx, 2, queue) };
    assert!(retired.is_empty());
    let prep = prep.expect("prep");
    assert!(prep.plan.is_concurrent);
    assert!(
        // SAFETY: Using matching mock device, queue, and funcs with zero wait semaphores.
        unsafe { record_and_submit_present(dev, queue, &funcs, &prep, ptr::null(), 0, false) }
            .is_some()
    );
    assert_eq!(mock.last_src_qf(), vk::VK_QUEUE_FAMILY_IGNORED);

    // SAFETY: Destroying mock swapchain with matching mock funcs.
    unsafe { vsc.destroy(dev, &funcs) };
}

#[test]
fn surface_reject_without_force_linear_marks_swapchain_out_of_date() {
    let _mock = MockVkGuard::new();
    let (client_stream, host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    let mut client = DmabufClient::from_stream(client_stream);
    let funcs = mock_funcs();
    let mem_props = mock_mem_props();
    let info = sample_create_info();
    let dev = 0x1000 as vk::VkDevice;

    // SAFETY: Using consistent mock Vulkan dispatch table and valid local structs.
    let mut vsc = unsafe {
        VirtualSwapchain::new(
            VirtualSwapchainCreate {
                device: dev,
                funcs: &funcs,
                mem_props: &mem_props,
                orig: &info,
                generation: 12,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                local_mods: None,
                force_linear: false,
            },
            &mut client,
        )
    }
    .expect("virtual swapchain created");

    let rej = DmabufMsg::SurfaceReject(DmabufSurfaceReject {
        generation: 12,
        force_linear: false,
    })
    .encode();
    send_msg_with_fds(host_stream.as_raw_fd(), &rej, &[]).expect("send reject");
    assert_eq!(
        vsc.drain_messages(None, &mut client),
        DrainOutcome::OutOfDate {
            force_linear: false
        }
    );
    assert!(!vsc.force_linear());

    // SAFETY: Destroying mock swapchain with matching mock funcs.
    unsafe { vsc.destroy(dev, &funcs) };
}

#[test]
fn prepare_present_defers_retired_cmd_pool_on_queue_family_switch() {
    let _mock = MockVkGuard::new();
    let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    let mut client = DmabufClient::from_stream(client_stream);
    let funcs = mock_funcs();
    let mem_props = mock_mem_props();
    let info = sample_create_info();
    let dev = 0x1000 as vk::VkDevice;
    let queue = 0x2000 as vk::VkQueue;

    // SAFETY: Using consistent mock Vulkan dispatch table and valid local structs.
    let mut vsc = unsafe {
        VirtualSwapchain::new(
            VirtualSwapchainCreate {
                device: dev,
                funcs: &funcs,
                mem_props: &mem_props,
                orig: &info,
                generation: 13,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                local_mods: None,
                force_linear: false,
            },
            &mut client,
        )
    }
    .expect("virtual swapchain created");

    // First present allocates a command pool for queue family 0 (no retired pools).
    let idx0 = vsc.try_acquire_slot(dev, &funcs).expect("slot 0");
    // SAFETY: Using matching mock device, queue, and funcs.
    let (prep0, retired0) = unsafe { vsc.prepare_present(dev, &funcs, idx0, 0, queue) };
    assert!(prep0.is_some());
    assert!(retired0.is_empty());
    vsc.cancel_acquired(idx0);

    // Switching to queue family 1 must defer the old pool rather than calling
    // vkDeviceWaitIdle inline inside prepare_present.
    let idx1 = vsc.try_acquire_slot(dev, &funcs).expect("slot 1");
    // SAFETY: Using matching mock device, queue, and funcs.
    let (prep1, retired1) = unsafe { vsc.prepare_present(dev, &funcs, idx1, 1, queue) };
    assert!(prep1.is_some());
    assert_eq!(retired1.len(), 1);
    assert_ne!(retired1[0], 0);
    // SAFETY: Using matching mock device and funcs; test owns retired pool.
    unsafe { destroy_retired_cmd_pools(dev, &funcs, &retired1) };
    vsc.cancel_acquired(idx1);

    // SAFETY: Destroying mock swapchain with matching mock funcs.
    unsafe { vsc.destroy(dev, &funcs) };
}
