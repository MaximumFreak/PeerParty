use super::SyncRelayOutcome;
use crate::vk;

mod glx_sync_relay_mock {
    use std::cell::Cell;
    use std::ffi::{c_int, c_void};
    use std::marker::PhantomData;

    use super::super::imp;
    use crate::vk;

    #[derive(Clone, Copy)]
    pub(super) enum OpaqueFdMode {
        Fixed(c_int),
        Pipe,
        Negative,
    }

    #[derive(Clone, Copy)]
    pub(super) struct MockState {
        pub next_sem: u64,
        pub created_handle_types: [u32; 2],
        pub created_count: u32,
        pub destroyed_count: u32,
        pub fail_on_create_call: u32,
        pub wait_idle_before_destroy: bool,
        pub wait_idle_called: bool,
        pub last_wait_sem: u64,
        pub last_signal_sem: u64,
        pub last_wait_stage: u32,
        pub last_cmd_buf_count: u32,
        pub submit_rc: vk::VkResult,
        pub opaque_fd_rc: vk::VkResult,
        pub opaque_fd_mode: OpaqueFdMode,
        pub sync_fd_rc: vk::VkResult,
        pub export_sync_fd: c_int,
    }

    impl MockState {
        const fn fresh(next_sem: u64, opaque_fd_mode: OpaqueFdMode) -> Self {
            Self {
                next_sem,
                created_handle_types: [0, 0],
                created_count: 0,
                destroyed_count: 0,
                fail_on_create_call: 0,
                wait_idle_before_destroy: false,
                wait_idle_called: false,
                last_wait_sem: 0,
                last_signal_sem: 0,
                last_wait_stage: 0,
                last_cmd_buf_count: 99,
                submit_rc: vk::VK_SUCCESS,
                opaque_fd_rc: vk::VK_SUCCESS,
                opaque_fd_mode,
                sync_fd_rc: vk::VK_SUCCESS,
                export_sync_fd: 42,
            }
        }
    }

    thread_local! {
        static STATE: Cell<MockState> =
            const { Cell::new(MockState::fresh(100, OpaqueFdMode::Fixed(11))) };
    }

    /// RAII guard scoping fresh thread-local GLX sync-relay Vulkan mocks to the
    /// current test and restoring prior state on drop (including across panics).
    #[must_use = "dropping the guard immediately restores the previous thread-local mock state"]
    pub(super) struct GlxSyncRelayMockGuard {
        prev: MockState,
        _not_send: PhantomData<*const ()>,
    }

    impl GlxSyncRelayMockGuard {
        pub(super) fn new(next_sem: u64, opaque_fd_mode: OpaqueFdMode) -> Self {
            let prev = STATE.with(|slot| slot.replace(MockState::fresh(next_sem, opaque_fd_mode)));
            Self {
                prev,
                _not_send: PhantomData,
            }
        }

        pub(super) fn state(&self) -> MockState {
            STATE.with(Cell::get)
        }

        pub(super) fn update(&self, f: impl FnOnce(&mut MockState)) {
            STATE.with(|slot| {
                let mut st = slot.get();
                f(&mut st);
                slot.set(st);
            });
        }

        pub(super) fn allocator(&self) -> imp::GlxVkAllocator {
            imp::GlxVkAllocator::new_for_test(
                imp::TestSyncRelayFuncs {
                    queue_submit: mock_queue_submit,
                    create_semaphore: mock_create_sem,
                    destroy_semaphore: mock_destroy_sem,
                    get_semaphore_fd: mock_get_sem_fd,
                    device_wait_idle: mock_wait_idle,
                },
                imp::TestImageFuncs {
                    destroy_instance: noop_destroy_inst,
                    destroy_device: noop_destroy_dev,
                    create_image: noop_create_img,
                    destroy_image: noop_destroy_img,
                    get_image_memory_requirements: noop_get_reqs,
                },
                imp::TestMemoryFuncs {
                    get_image_subresource_layout: noop_get_layout,
                    allocate_memory: noop_alloc_mem,
                    free_memory: noop_free_mem,
                    bind_image_memory: noop_bind_mem,
                    get_memory_fd: noop_get_mem_fd,
                },
            )
        }
    }

    impl Drop for GlxSyncRelayMockGuard {
        fn drop(&mut self) {
            let _ = STATE.try_with(|slot| slot.set(self.prev));
        }
    }

    unsafe extern "C" fn mock_create_sem(
        _: vk::VkDevice,
        info: *const vk::VkSemaphoreCreateInfo,
        _: *const c_void,
        out: *mut vk::VkSemaphore,
    ) -> vk::VkResult {
        let mut sem = 0u64;
        let mut failed = false;
        STATE.with(|slot| {
            let mut st = slot.get();
            let idx = st.created_count as usize;
            st.created_count += 1;
            if st.created_count == st.fail_on_create_call {
                failed = true;
            } else {
                // SAFETY: Mock test passes a valid `VkSemaphoreCreateInfo` pointer.
                let p_next = unsafe { (*info).p_next }.cast::<vk::VkExportSemaphoreCreateInfo>();
                if !p_next.is_null() && idx < st.created_handle_types.len() {
                    // SAFETY: `p_next` is non-null and points to `VkExportSemaphoreCreateInfo` in this test mock.
                    st.created_handle_types[idx] = unsafe { (*p_next).handle_types };
                }
                sem = st.next_sem;
                st.next_sem += 1;
            }
            slot.set(st);
        });
        // SAFETY: Mock test passes a valid writable `out` pointer.
        unsafe { *out = sem };
        if failed {
            vk::VK_ERROR_INITIALIZATION_FAILED
        } else {
            vk::VK_SUCCESS
        }
    }

    unsafe extern "C" fn mock_destroy_sem(_: vk::VkDevice, _: vk::VkSemaphore, _: *const c_void) {
        STATE.with(|slot| {
            let mut st = slot.get();
            if st.wait_idle_called {
                st.wait_idle_before_destroy = true;
            }
            st.destroyed_count += 1;
            slot.set(st);
        });
    }

    unsafe extern "C" fn mock_get_sem_fd(
        _: vk::VkDevice,
        info: *const vk::VkSemaphoreGetFdInfoKHR,
        out_fd: *mut c_int,
    ) -> vk::VkResult {
        let st = STATE.with(Cell::get);
        // SAFETY: Mock test passes a valid `VkSemaphoreGetFdInfoKHR` pointer.
        let handle_type = unsafe { (*info).handle_type };
        if handle_type == vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT {
            if st.opaque_fd_rc != vk::VK_SUCCESS {
                return st.opaque_fd_rc;
            }
            match st.opaque_fd_mode {
                OpaqueFdMode::Fixed(fd) => {
                    // SAFETY: Mock test passes a valid writable `out_fd` pointer.
                    unsafe { *out_fd = fd };
                    vk::VK_SUCCESS
                }
                OpaqueFdMode::Negative => {
                    // SAFETY: Mock test passes a valid writable `out_fd` pointer.
                    unsafe { *out_fd = -1 };
                    vk::VK_SUCCESS
                }
                OpaqueFdMode::Pipe => {
                    let mut fds = [-1 as c_int; 2];
                    // SAFETY: `fds` is a valid 2-element `c_int` buffer.
                    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                        return vk::VK_ERROR_INITIALIZATION_FAILED;
                    }
                    // SAFETY: Both pipe fds are open and `out_fd` is valid for writing.
                    unsafe {
                        libc::close(fds[1]);
                        *out_fd = fds[0];
                    }
                    vk::VK_SUCCESS
                }
            }
        } else {
            if st.sync_fd_rc == vk::VK_SUCCESS {
                // SAFETY: Mock test passes a valid writable `out_fd` pointer.
                unsafe { *out_fd = st.export_sync_fd };
            }
            st.sync_fd_rc
        }
    }

    unsafe extern "C" fn mock_queue_submit(
        _: vk::VkQueue,
        count: u32,
        submits: *const vk::VkSubmitInfo,
        _: vk::VkFence,
    ) -> vk::VkResult {
        assert_eq!(count, 1);
        // SAFETY: Mock test passes a valid single `VkSubmitInfo` pointer.
        let s = unsafe { &*submits };
        STATE.with(|slot| {
            let mut st = slot.get();
            st.last_cmd_buf_count = s.command_buffer_count;
            // SAFETY: Mock test populates 1 wait semaphore, stage mask, and signal semaphore.
            st.last_wait_sem = unsafe { *s.p_wait_semaphores };
            // SAFETY: Mock test populates 1 wait destination stage mask entry.
            st.last_wait_stage = unsafe { *s.p_wait_dst_stage_mask };
            // SAFETY: Mock test populates 1 signal semaphore entry.
            st.last_signal_sem = unsafe { *s.p_signal_semaphores };
            slot.set(st);
            st.submit_rc
        })
    }

    unsafe extern "C" fn mock_wait_idle(_: vk::VkDevice) -> vk::VkResult {
        STATE.with(|slot| {
            let mut st = slot.get();
            st.wait_idle_called = true;
            slot.set(st);
        });
        vk::VK_SUCCESS
    }

    unsafe extern "C" fn noop_destroy_inst(_: vk::VkInstance, _: *const c_void) {}
    unsafe extern "C" fn noop_destroy_dev(_: vk::VkDevice, _: *const c_void) {}
    unsafe extern "C" fn noop_create_img(
        _: vk::VkDevice,
        _: *const vk::VkImageCreateInfo,
        _: *const c_void,
        _: *mut vk::VkImage,
    ) -> vk::VkResult {
        vk::VK_ERROR_INITIALIZATION_FAILED
    }
    unsafe extern "C" fn noop_destroy_img(_: vk::VkDevice, _: vk::VkImage, _: *const c_void) {}
    unsafe extern "C" fn noop_get_reqs(
        _: vk::VkDevice,
        _: vk::VkImage,
        _: *mut vk::VkMemoryRequirements,
    ) {
    }
    unsafe extern "C" fn noop_get_layout(
        _: vk::VkDevice,
        _: vk::VkImage,
        _: *const vk::VkImageSubresource,
        _: *mut vk::VkSubresourceLayout,
    ) {
    }
    unsafe extern "C" fn noop_alloc_mem(
        _: vk::VkDevice,
        _: *const vk::VkMemoryAllocateInfo,
        _: *const c_void,
        _: *mut vk::VkDeviceMemory,
    ) -> vk::VkResult {
        vk::VK_ERROR_INITIALIZATION_FAILED
    }
    unsafe extern "C" fn noop_free_mem(_: vk::VkDevice, _: vk::VkDeviceMemory, _: *const c_void) {}
    unsafe extern "C" fn noop_bind_mem(
        _: vk::VkDevice,
        _: vk::VkImage,
        _: vk::VkDeviceMemory,
        _: vk::VkDeviceSize,
    ) -> vk::VkResult {
        vk::VK_ERROR_INITIALIZATION_FAILED
    }
    unsafe extern "C" fn noop_get_mem_fd(
        _: vk::VkDevice,
        _: *const vk::VkMemoryGetFdInfoKHR,
        _: *mut c_int,
    ) -> vk::VkResult {
        vk::VK_ERROR_INITIALIZATION_FAILED
    }
}

#[test]
fn glx_sync_relay_submits_two_semaphore_handoff_and_cleans_up() {
    use glx_sync_relay_mock::{GlxSyncRelayMockGuard, OpaqueFdMode};

    let mock = GlxSyncRelayMockGuard::new(100, OpaqueFdMode::Fixed(11));
    let alloc = mock.allocator();

    assert!(alloc.supports_sync_relay());
    // SAFETY: Mock allocator provides valid semaphore and queue stubs for this test.
    let (gl_to_vk, export_sem, opaque_fd) = unsafe { alloc.create_sync_relay() }.unwrap();
    assert_eq!(gl_to_vk, 100);
    assert_eq!(export_sem, 101);
    assert_eq!(opaque_fd, 11);
    let st = mock.state();
    assert_eq!(
        st.created_handle_types[0],
        vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT
    );
    assert_eq!(
        st.created_handle_types[1],
        vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT
    );

    // Live sync_fd export via 0-command-buffer queue submit.
    assert_eq!(
        // SAFETY: Semaphores were just returned by `create_sync_relay` on this mock allocator.
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::SyncFd(42)
    );
    let st = mock.state();
    assert_eq!(st.last_cmd_buf_count, 0);
    assert_eq!(st.last_wait_sem, gl_to_vk);
    assert_eq!(st.last_wait_stage, vk::VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
    assert_eq!(st.last_signal_sem, export_sem);

    // Already-signaled (-1) sync_fd export.
    mock.update(|s| s.export_sync_fd = -1);
    assert_eq!(
        // SAFETY: Semaphores are live on this mock allocator.
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::AlreadySignaled
    );

    // Export error falls back cleanly.
    mock.update(|s| s.sync_fd_rc = vk::VK_ERROR_INITIALIZATION_FAILED);
    assert_eq!(
        // SAFETY: Semaphores are live on this mock allocator.
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::Fallback
    );

    // Submit error falls back cleanly.
    mock.update(|s| {
        s.sync_fd_rc = vk::VK_SUCCESS;
        s.submit_rc = vk::VK_ERROR_INITIALIZATION_FAILED;
    });
    assert_eq!(
        // SAFETY: Semaphores are live on this mock allocator.
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::Fallback
    );

    // Cleanup waits idle before destroying both semaphores.
    // SAFETY: Semaphores are live and freed exactly once here.
    unsafe { alloc.free_sync_relay(gl_to_vk, export_sem) };
    let st = mock.state();
    assert!(st.wait_idle_before_destroy);
    assert_eq!(st.destroyed_count, 2);
}

#[test]
fn glx_sync_relay_creation_errors_clean_up_partial_semaphores_and_fds() {
    use glx_sync_relay_mock::{GlxSyncRelayMockGuard, OpaqueFdMode};

    let mock = GlxSyncRelayMockGuard::new(300, OpaqueFdMode::Pipe);
    let alloc = mock.allocator();

    // 1. Failure on first vkCreateSemaphore returns None without destroying anything.
    mock.update(|s| {
        s.created_count = 0;
        s.destroyed_count = 0;
        s.fail_on_create_call = 1;
    });
    assert!(
        // SAFETY: Mock allocator provides valid semaphore creation stubs.
        unsafe { alloc.create_sync_relay() }.is_none()
    );
    assert_eq!(mock.state().destroyed_count, 0);

    // 2. Failure exporting OPAQUE_FD destroys the first semaphore cleanly.
    mock.update(|s| {
        s.created_count = 0;
        s.destroyed_count = 0;
        s.fail_on_create_call = 0;
        s.opaque_fd_rc = vk::VK_ERROR_INITIALIZATION_FAILED;
    });
    assert!(
        // SAFETY: Mock allocator provides valid semaphore creation and export stubs.
        unsafe { alloc.create_sync_relay() }.is_none()
    );
    assert_eq!(mock.state().destroyed_count, 1);

    // 3. Negative opaque_fd with VK_SUCCESS also cleans up the first semaphore.
    mock.update(|s| {
        s.created_count = 0;
        s.destroyed_count = 0;
        s.opaque_fd_rc = vk::VK_SUCCESS;
        s.opaque_fd_mode = OpaqueFdMode::Negative;
    });
    assert!(
        // SAFETY: Mock allocator provides valid semaphore creation and export stubs.
        unsafe { alloc.create_sync_relay() }.is_none()
    );
    assert_eq!(mock.state().destroyed_count, 1);

    // 4. Failure on second vkCreateSemaphore closes the exported pipe fd and destroys sem 1.
    mock.update(|s| {
        s.created_count = 0;
        s.destroyed_count = 0;
        s.opaque_fd_mode = OpaqueFdMode::Pipe;
        s.fail_on_create_call = 2;
    });
    assert!(
        // SAFETY: Mock allocator provides valid semaphore creation and pipe-backed export stubs.
        unsafe { alloc.create_sync_relay() }.is_none()
    );
    assert_eq!(mock.state().destroyed_count, 1);
}
