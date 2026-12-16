use super::*;

#[test]
fn gl_layer_env_gating_requires_socket_and_respects_opt_out() {
    assert!(!check_gl_enabled(None, None));
    assert!(!check_gl_enabled(None, Some("")));
    assert!(!check_gl_enabled(None, Some("   ")));
    assert!(check_gl_enabled(None, Some("/run/user/1000/pp.sock")));
    assert!(check_gl_enabled(Some("1"), Some("/run/user/1000/pp.sock")));
    assert!(check_gl_enabled(Some("on"), Some("/run/user/1000/pp.sock")));
    assert!(check_gl_enabled(
        Some("true"),
        Some("/run/user/1000/pp.sock")
    ));
    assert!(!check_gl_enabled(Some("0"), Some("/run/user/1000/pp.sock")));
    assert!(!check_gl_enabled(
        Some("off"),
        Some("/run/user/1000/pp.sock")
    ));
    assert!(!check_gl_enabled(
        Some("false"),
        Some("/run/user/1000/pp.sock")
    ));
    assert!(!check_gl_enabled(
        Some("no"),
        Some("/run/user/1000/pp.sock")
    ));
    assert!(!check_gl_enabled(
        Some(" OFF "),
        Some("/run/user/1000/pp.sock")
    ));
}

#[test]
fn drm_fourcc_maps_supported_formats_and_rejects_unknown() {
    assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_ABGR8888), Some((37, 28)));
    assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_XBGR8888), Some((37, 28)));
    assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_ARGB8888), Some((44, 87)));
    assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_XRGB8888), Some((44, 87)));
    assert_eq!(
        drm_fourcc_to_formats(DRM_FORMAT_ABGR2101010),
        Some((64, 24))
    );
    assert_eq!(
        drm_fourcc_to_formats(DRM_FORMAT_ABGR16161616F),
        Some((97, 10))
    );
    assert_eq!(drm_fourcc_to_formats(fourcc(b'N', b'V', b'1', b'2')), None);
    assert_eq!(drm_fourcc_to_formats(0), None);
}

#[test]
fn upright_blit_rect_bounds_dimensions() {
    assert_eq!(upright_blit_rect(1280, 720), Some((0, 0, 1280, 720)));
    assert_eq!(upright_blit_rect(1, 1), Some((0, 0, 1, 1)));
    assert_eq!(upright_blit_rect(0, 720), None);
    assert_eq!(upright_blit_rect(1280, 0), None);
    assert_eq!(upright_blit_rect(MAX_DIMENSION + 1, 720), None);
    assert_eq!(upright_blit_rect(1280, MAX_DIMENSION + 1), None);
}

#[test]
fn glx_size_cache_throttles_queries_and_invalidates_on_change() {
    let mut cache = None;
    let mut calls = 0u32;
    let mut cur_size = Some((1280, 720));

    // First frame queries immediately.
    assert_eq!(
        GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x100, || {
            calls += 1;
            cur_size
        }),
        Some((1280, 720))
    );
    assert_eq!(calls, 1);

    // Next `GLX_SIZE_REQUERY_INTERVAL - 1` frames on same (dpy, drawable) hit cache.
    for _ in 1..GLX_SIZE_REQUERY_INTERVAL {
        assert_eq!(
            GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x100, || {
                calls += 1;
                Some((1920, 1080))
            }),
            Some((1280, 720))
        );
    }
    assert_eq!(calls, 1);

    // Interval elapsed: re-queries and picks up resize.
    cur_size = Some((1920, 1080));
    assert_eq!(
        GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x100, || {
            calls += 1;
            cur_size
        }),
        Some((1920, 1080))
    );
    assert_eq!(calls, 2);

    // Switching drawable or display invalidates immediately.
    assert_eq!(
        GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x200, || {
            calls += 1;
            Some((800, 600))
        }),
        Some((800, 600))
    );
    assert_eq!(calls, 3);
    assert_eq!(
        GlxSizeCache::lookup_or_query(&mut cache, 0x20, 0x200, || {
            calls += 1;
            Some((640, 480))
        }),
        Some((640, 480))
    );
    assert_eq!(calls, 4);

    // Failed query clears the cache.
    assert_eq!(
        GlxSizeCache::lookup_or_query(&mut cache, 0x20, 0x300, || {
            calls += 1;
            None
        }),
        None
    );
    assert_eq!(cache, None);
    assert_eq!(calls, 5);
}

#[test]
fn validate_exported_planes_enforces_modifier_and_stride_invariants() {
    // Valid linear single-plane export.
    let (pc, planes) =
        validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[0], &[5120], false).unwrap();
    assert_eq!(pc, 1);
    assert_eq!(
        planes[0],
        DmabufPlane {
            offset: 0,
            stride: 5120
        }
    );

    // Linear with >1 plane is rejected.
    assert_eq!(
        validate_exported_planes(2, DRM_FORMAT_MOD_LINEAR, &[0, 4096], &[5120, 256], true),
        None
    );

    // Non-linear modifier requires host modifier support.
    let tiled = 0x0200_0000_0000_0001u64;
    assert_eq!(
        validate_exported_planes(2, tiled, &[0, 4096], &[5120, 256], false),
        None
    );
    let (pc2, planes2) =
        validate_exported_planes(2, tiled, &[0, 4096], &[5120, 256], true).unwrap();
    assert_eq!(pc2, 2);
    assert_eq!(
        planes2[0],
        DmabufPlane {
            offset: 0,
            stride: 5120
        }
    );
    assert_eq!(
        planes2[1],
        DmabufPlane {
            offset: 4096,
            stride: 256
        }
    );

    // Zero/negative stride, negative offset, or out-of-range plane count rejected.
    assert_eq!(
        validate_exported_planes(0, DRM_FORMAT_MOD_LINEAR, &[0], &[5120], true),
        None
    );
    assert_eq!(
        validate_exported_planes((MAX_PLANES as i32) + 1, tiled, &[0; 5], &[5120; 5], true),
        None
    );
    assert_eq!(
        validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[-1], &[5120], true),
        None
    );
    assert_eq!(
        validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[0], &[0], true),
        None
    );
    assert_eq!(
        validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[0], &[-4], true),
        None
    );
}

#[test]
fn ext_string_has_matches_exact_tokens_only() {
    let exts = "EGL_KHR_image_base EGL_MESA_image_dma_buf_export EGL_KHR_gl_texture_2D_image";
    assert!(ext_string_has(exts, "EGL_MESA_image_dma_buf_export"));
    assert!(ext_string_has(exts, "EGL_KHR_image_base"));
    assert!(!ext_string_has(exts, "EGL_MESA_image_dma_buf"));
    assert!(!ext_string_has(exts, ""));
}

#[test]
fn select_free_slot_rotates_from_seq_and_handles_all_busy() {
    assert_eq!(select_free_slot(0, &[true, true, true]), Some(0));
    assert_eq!(select_free_slot(1, &[true, false, true]), Some(2));
    assert_eq!(select_free_slot(2, &[true, false, false]), Some(0));
    assert_eq!(select_free_slot(0, &[false, false, false]), None);
    assert_eq!(select_free_slot(0, &[]), None);
}

#[test]
fn validate_export_query_bounds_plane_count_before_export() {
    assert_eq!(
        validate_export_query(1, DRM_FORMAT_MOD_LINEAR, false),
        Some(1)
    );
    assert_eq!(validate_export_query(0, DRM_FORMAT_MOD_LINEAR, true), None);
    assert_eq!(validate_export_query(-1, DRM_FORMAT_MOD_LINEAR, true), None);
    assert_eq!(
        validate_export_query((MAX_PLANES as i32) + 1, 0x0200_0000_0000_0001, true),
        None
    );
    assert_eq!(validate_export_query(2, DRM_FORMAT_MOD_LINEAR, true), None);
    assert_eq!(validate_export_query(2, 0x0200_0000_0000_0001, false), None);
    assert_eq!(
        validate_export_query(2, 0x0200_0000_0000_0001, true),
        Some(2)
    );
}

#[test]
fn vk_capture_active_tracks_live_swapchain_refcount() {
    assert!(!crate::vk_capture_active());
    crate::inc_vk_capture_swapchains();
    assert!(crate::vk_capture_active());
    crate::inc_vk_capture_swapchains();
    crate::dec_vk_capture_swapchains(1);
    assert!(crate::vk_capture_active());
    crate::dec_vk_capture_swapchains(1);
    assert!(!crate::vk_capture_active());
    // Saturating decrement never underflows.
    crate::dec_vk_capture_swapchains(3);
    assert!(!crate::vk_capture_active());
}

#[test]
fn gl_skip_swap_env_defaults_on_and_respects_opt_out() {
    assert!(check_gl_skip_swap(None));
    assert!(check_gl_skip_swap(Some("")));
    assert!(check_gl_skip_swap(Some("1")));
    assert!(check_gl_skip_swap(Some("on")));
    assert!(check_gl_skip_swap(Some("true")));
    assert!(check_gl_skip_swap(Some("yes")));
    assert!(!check_gl_skip_swap(Some("0")));
    assert!(!check_gl_skip_swap(Some("false")));
    assert!(!check_gl_skip_swap(Some("off")));
    assert!(!check_gl_skip_swap(Some("no")));
    assert!(!check_gl_skip_swap(Some(" OFF ")));
}

#[test]
fn should_skip_real_swap_enforces_dmabuf_live_pacing_zink_resize_and_keepalive() {
    let dims = (1280, 720);
    // Steady-state captured frame with active DMA-BUF, live compositor, and pacer -> skip.
    assert!(should_skip_real_swap(
        true,
        true,
        false,
        true,
        true,
        true,
        dims,
        Some(dims),
        0
    ));
    // Opt-out env var -> do not skip.
    assert!(!should_skip_real_swap(
        false,
        true,
        false,
        true,
        true,
        true,
        dims,
        Some(dims),
        0
    ));
    // Frame was not captured/published this swap -> do not skip.
    assert!(!should_skip_real_swap(
        true,
        false,
        false,
        true,
        true,
        true,
        dims,
        Some(dims),
        0
    ));
    // Lower Vulkan layer (e.g. Zink) active -> do not skip.
    assert!(!should_skip_real_swap(
        true,
        true,
        true,
        true,
        true,
        true,
        dims,
        Some(dims),
        0
    ));
    // Host DMA-BUF surface not active yet -> do not skip.
    assert!(!should_skip_real_swap(
        true,
        true,
        false,
        false,
        true,
        true,
        dims,
        Some(dims),
        0
    ));
    // Compositor not live -> do not skip.
    assert!(!should_skip_real_swap(
        true,
        true,
        false,
        true,
        false,
        true,
        dims,
        Some(dims),
        0
    ));
    // FramePacer not active -> do not skip (prevents VSync'd games from spinning uncapped).
    assert!(!should_skip_real_swap(
        true,
        true,
        false,
        true,
        true,
        false,
        dims,
        Some(dims),
        0
    ));
    // First frame or resize -> force real swap so DRI3/Wayland reallocates backbuffer.
    assert!(!should_skip_real_swap(
        true, true, false, true, true, true, dims, None, 0
    ));
    assert!(!should_skip_real_swap(
        true,
        true,
        false,
        true,
        true,
        true,
        (1920, 1080),
        Some(dims),
        0
    ));
    assert!(!should_skip_real_swap(
        true,
        true,
        false,
        true,
        true,
        true,
        (0, 720),
        Some((0, 720)),
        0
    ));
    // Periodic keepalive: allow skipping frames 1..59, force real swap on 60th.
    assert!(should_skip_real_swap(
        true,
        true,
        false,
        true,
        true,
        true,
        dims,
        Some(dims),
        KEEPALIVE_SWAP_INTERVAL - 2
    ));
    assert!(!should_skip_real_swap(
        true,
        true,
        false,
        true,
        true,
        true,
        dims,
        Some(dims),
        KEEPALIVE_SWAP_INTERVAL - 1
    ));
}

#[test]
fn on_drawable_change_invalidates_cached_fb_props_and_skip_state() {
    let mut last_drawable = None;
    let mut last_real_swap_size = Some((1280, 720));
    let mut skipped_since_real = 12;
    let mut fb_props = Some(DefaultFbProps {
        is_double_buffered: false,
        needs_srgb_disable: true,
        default_read_buf_ok: true,
    });

    // First binding to drawable 0x1001 invalidates initial state.
    assert!(on_drawable_change(
        &mut last_drawable,
        0x1001,
        &mut last_real_swap_size,
        &mut skipped_since_real,
        Some(&mut fb_props),
    ));
    assert_eq!(last_drawable, Some(0x1001));
    assert_eq!(last_real_swap_size, None);
    assert_eq!(skipped_since_real, 0);
    assert_eq!(fb_props, None);

    // Steady-state frames on the same drawable preserve cached props and skip counters.
    last_real_swap_size = Some((1280, 720));
    skipped_since_real = 5;
    let cached = DefaultFbProps {
        is_double_buffered: true,
        needs_srgb_disable: true,
        default_read_buf_ok: true,
    };
    fb_props = Some(cached);
    assert!(!on_drawable_change(
        &mut last_drawable,
        0x1001,
        &mut last_real_swap_size,
        &mut skipped_since_real,
        Some(&mut fb_props),
    ));
    assert_eq!(last_real_swap_size, Some((1280, 720)));
    assert_eq!(skipped_since_real, 5);
    assert_eq!(fb_props, Some(cached));

    // Switching to a different drawable/surface (even at the same resolution) forces
    // re-querying GL_DOUBLEBUFFER/sRGB encoding and a real first swap.
    assert!(on_drawable_change(
        &mut last_drawable,
        0x2002,
        &mut last_real_swap_size,
        &mut skipped_since_real,
        Some(&mut fb_props),
    ));
    assert_eq!(last_drawable, Some(0x2002));
    assert_eq!(last_real_swap_size, None);
    assert_eq!(skipped_since_real, 0);
    assert_eq!(fb_props, None);
    assert!(!should_skip_real_swap(
        true,
        true,
        false,
        true,
        true,
        true,
        (1280, 720),
        last_real_swap_size,
        skipped_since_real,
    ));
}

#[test]
fn gl_version_at_least_parses_desktop_gl_and_rejects_gles() {
    assert!(gl_version_at_least("4.5 (Core Profile) Mesa 24.1", 4, 5));
    assert!(gl_version_at_least("4.6.0 NVIDIA 555.58", 4, 5));
    assert!(gl_version_at_least("5.0", 4, 5));
    assert!(!gl_version_at_least(
        "4.4 (Compatibility Profile) Mesa 24.1",
        4,
        5
    ));
    assert!(!gl_version_at_least("3.3 Core", 4, 5));
    assert!(!gl_version_at_least("OpenGL ES 3.2 Mesa 24.1", 4, 5));
    assert!(!gl_version_at_least("", 4, 5));
}

#[test]
fn is_default_read_buffer_matches_expected_back_and_front_enums() {
    // Double-buffered: GL_BACK (0x0405) or GL_BACK_LEFT (0x0402).
    assert!(is_default_read_buffer(0x0405, true));
    assert!(is_default_read_buffer(0x0402, true));
    assert!(!is_default_read_buffer(0x0404, true));
    assert!(!is_default_read_buffer(0x0400, true));
    assert!(!is_default_read_buffer(0, true));
    // Single-buffered: GL_FRONT (0x0404) or GL_FRONT_LEFT (0x0400).
    assert!(is_default_read_buffer(0x0404, false));
    assert!(is_default_read_buffer(0x0400, false));
    assert!(!is_default_read_buffer(0x0405, false));
    assert!(!is_default_read_buffer(0x0402, false));
}

#[test]
fn has_gl_semaphore_fd_exts_requires_both_exact_extensions() {
    assert!(has_gl_semaphore_fd_exts(
        "GL_EXT_memory_object GL_EXT_semaphore GL_EXT_semaphore_fd GL_ARB_sync"
    ));
    assert!(!has_gl_semaphore_fd_exts(
        "GL_EXT_semaphore GL_EXT_semaphore_win32"
    ));
    assert!(!has_gl_semaphore_fd_exts("GL_EXT_semaphore_fd"));
    assert!(!has_gl_semaphore_fd_exts(
        "GL_EXT_semaphore_fd_extra GL_EXT_semaphore"
    ));
    assert!(!has_gl_semaphore_fd_exts(""));
}

#[test]
fn vk_supports_sync_relay_requires_extension_and_both_exportable_handle_types() {
    let exp = crate::vk::VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT;
    assert!(vk_supports_sync_relay(true, exp, exp));
    assert!(vk_supports_sync_relay(true, exp | 0x2, exp | 0x2));
    assert!(!vk_supports_sync_relay(false, exp, exp));
    assert!(!vk_supports_sync_relay(true, 0, exp));
    assert!(!vk_supports_sync_relay(true, exp, 0));
    assert!(!vk_supports_sync_relay(true, 0x2, exp));
}

#[test]
fn classify_sync_fd_export_distinguishes_live_fd_already_signaled_and_error() {
    assert_eq!(
        classify_sync_fd_export(crate::vk::VK_SUCCESS, 17),
        SyncRelayOutcome::SyncFd(17)
    );
    assert_eq!(
        classify_sync_fd_export(crate::vk::VK_SUCCESS, 0),
        SyncRelayOutcome::SyncFd(0)
    );
    assert_eq!(
        classify_sync_fd_export(crate::vk::VK_SUCCESS, -1),
        SyncRelayOutcome::AlreadySignaled
    );
    assert_eq!(
        classify_sync_fd_export(crate::vk::VK_ERROR_INITIALIZATION_FAILED, 17),
        SyncRelayOutcome::Fallback
    );
    assert_eq!(
        classify_sync_fd_export(crate::vk::VK_ERROR_INITIALIZATION_FAILED, -1),
        SyncRelayOutcome::Fallback
    );
}

#[cfg(target_os = "linux")]
#[test]
fn glx_sync_relay_submits_two_semaphore_handoff_and_cleans_up() {
    use std::ffi::{c_int, c_void};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

    use crate::vk;

    static NEXT_SEM: AtomicU64 = AtomicU64::new(100);
    static CREATED_HANDLE_TYPES: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
    static CREATED_COUNT: AtomicU32 = AtomicU32::new(0);
    static DESTROYED_COUNT: AtomicU32 = AtomicU32::new(0);
    static WAIT_IDLE_BEFORE_DESTROY: AtomicBool = AtomicBool::new(false);
    static WAIT_IDLE_CALLED: AtomicBool = AtomicBool::new(false);
    static LAST_WAIT_SEM: AtomicU64 = AtomicU64::new(0);
    static LAST_SIGNAL_SEM: AtomicU64 = AtomicU64::new(0);
    static LAST_WAIT_STAGE: AtomicU32 = AtomicU32::new(0);
    static LAST_CMD_BUF_COUNT: AtomicU32 = AtomicU32::new(99);
    static SUBMIT_RC: AtomicI32 = AtomicI32::new(vk::VK_SUCCESS);
    static GET_FD_RC: AtomicI32 = AtomicI32::new(vk::VK_SUCCESS);
    static EXPORT_SYNC_FD: AtomicI32 = AtomicI32::new(42);

    unsafe extern "C" fn mock_create_sem(
        _: vk::VkDevice,
        info: *const vk::VkSemaphoreCreateInfo,
        _: *const c_void,
        out: *mut vk::VkSemaphore,
    ) -> vk::VkResult {
        let idx = CREATED_COUNT.fetch_add(1, Ordering::SeqCst) as usize;
        let p_next = unsafe { (*info).p_next }.cast::<vk::VkExportSemaphoreCreateInfo>();
        if !p_next.is_null() && idx < CREATED_HANDLE_TYPES.len() {
            CREATED_HANDLE_TYPES[idx].store(unsafe { (*p_next).handle_types }, Ordering::SeqCst);
        }
        unsafe { *out = NEXT_SEM.fetch_add(1, Ordering::SeqCst) };
        vk::VK_SUCCESS
    }

    unsafe extern "C" fn mock_destroy_sem(_: vk::VkDevice, _: vk::VkSemaphore, _: *const c_void) {
        if WAIT_IDLE_CALLED.load(Ordering::SeqCst) {
            WAIT_IDLE_BEFORE_DESTROY.store(true, Ordering::SeqCst);
        }
        DESTROYED_COUNT.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn mock_get_sem_fd(
        _: vk::VkDevice,
        info: *const vk::VkSemaphoreGetFdInfoKHR,
        out_fd: *mut c_int,
    ) -> vk::VkResult {
        let handle_type = unsafe { (*info).handle_type };
        if handle_type == vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT {
            unsafe { *out_fd = 11 };
            vk::VK_SUCCESS
        } else {
            let rc = GET_FD_RC.load(Ordering::SeqCst);
            if rc == vk::VK_SUCCESS {
                unsafe { *out_fd = EXPORT_SYNC_FD.load(Ordering::SeqCst) };
            }
            rc
        }
    }

    unsafe extern "C" fn mock_queue_submit(
        _: vk::VkQueue,
        count: u32,
        submits: *const vk::VkSubmitInfo,
        _: vk::VkFence,
    ) -> vk::VkResult {
        assert_eq!(count, 1);
        let s = unsafe { &*submits };
        LAST_CMD_BUF_COUNT.store(s.command_buffer_count, Ordering::SeqCst);
        LAST_WAIT_SEM.store(unsafe { *s.p_wait_semaphores }, Ordering::SeqCst);
        LAST_WAIT_STAGE.store(unsafe { *s.p_wait_dst_stage_mask }, Ordering::SeqCst);
        LAST_SIGNAL_SEM.store(unsafe { *s.p_signal_semaphores }, Ordering::SeqCst);
        SUBMIT_RC.load(Ordering::SeqCst)
    }

    unsafe extern "C" fn mock_wait_idle(_: vk::VkDevice) -> vk::VkResult {
        WAIT_IDLE_CALLED.store(true, Ordering::SeqCst);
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

    let alloc = imp::GlxVkAllocator::new_for_test(
        mock_queue_submit,
        mock_create_sem,
        mock_destroy_sem,
        mock_get_sem_fd,
        mock_wait_idle,
        noop_destroy_inst,
        noop_destroy_dev,
        noop_create_img,
        noop_destroy_img,
        noop_get_reqs,
        noop_get_layout,
        noop_alloc_mem,
        noop_free_mem,
        noop_bind_mem,
        noop_get_mem_fd,
    );

    assert!(alloc.supports_sync_relay());
    let (gl_to_vk, export_sem, opaque_fd) = unsafe { alloc.create_sync_relay() }.unwrap();
    assert_eq!(gl_to_vk, 100);
    assert_eq!(export_sem, 101);
    assert_eq!(opaque_fd, 11);
    assert_eq!(
        CREATED_HANDLE_TYPES[0].load(Ordering::SeqCst),
        vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT
    );
    assert_eq!(
        CREATED_HANDLE_TYPES[1].load(Ordering::SeqCst),
        vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT
    );

    // Live sync_fd export via 0-command-buffer queue submit.
    assert_eq!(
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::SyncFd(42)
    );
    assert_eq!(LAST_CMD_BUF_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(LAST_WAIT_SEM.load(Ordering::SeqCst), gl_to_vk);
    assert_eq!(
        LAST_WAIT_STAGE.load(Ordering::SeqCst),
        vk::VK_PIPELINE_STAGE_ALL_COMMANDS_BIT
    );
    assert_eq!(LAST_SIGNAL_SEM.load(Ordering::SeqCst), export_sem);

    // Already-signaled (-1) sync_fd export.
    EXPORT_SYNC_FD.store(-1, Ordering::SeqCst);
    assert_eq!(
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::AlreadySignaled
    );

    // Export error falls back cleanly.
    GET_FD_RC.store(vk::VK_ERROR_INITIALIZATION_FAILED, Ordering::SeqCst);
    assert_eq!(
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::Fallback
    );

    // Submit error falls back cleanly.
    GET_FD_RC.store(vk::VK_SUCCESS, Ordering::SeqCst);
    SUBMIT_RC.store(vk::VK_ERROR_INITIALIZATION_FAILED, Ordering::SeqCst);
    assert_eq!(
        unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
        SyncRelayOutcome::Fallback
    );

    // Cleanup waits idle before destroying both semaphores.
    unsafe { alloc.free_sync_relay(gl_to_vk, export_sem) };
    assert!(WAIT_IDLE_BEFORE_DESTROY.load(Ordering::SeqCst));
    assert_eq!(DESTROYED_COUNT.load(Ordering::SeqCst), 2);
}

#[cfg(target_os = "linux")]
#[test]
fn glx_sync_relay_creation_errors_clean_up_partial_semaphores_and_fds() {
    use std::ffi::{c_int, c_void};
    use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

    use crate::vk;

    static NEXT_SEM: AtomicU64 = AtomicU64::new(300);
    static FAIL_ON_CREATE_CALL: AtomicU32 = AtomicU32::new(0);
    static CREATE_CALLS: AtomicU32 = AtomicU32::new(0);
    static DESTROYED_SEMS: AtomicU32 = AtomicU32::new(0);
    static OPAQUE_FD_RC: AtomicI32 = AtomicI32::new(vk::VK_SUCCESS);
    static RETURN_NEG_FD: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn mock_create_sem(
        _: vk::VkDevice,
        _: *const vk::VkSemaphoreCreateInfo,
        _: *const c_void,
        out: *mut vk::VkSemaphore,
    ) -> vk::VkResult {
        let call = CREATE_CALLS.fetch_add(1, Ordering::SeqCst) + 1;
        if call == FAIL_ON_CREATE_CALL.load(Ordering::SeqCst) {
            unsafe { *out = 0 };
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        unsafe { *out = NEXT_SEM.fetch_add(1, Ordering::SeqCst) };
        vk::VK_SUCCESS
    }

    unsafe extern "C" fn mock_destroy_sem(_: vk::VkDevice, _: vk::VkSemaphore, _: *const c_void) {
        DESTROYED_SEMS.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn mock_get_sem_fd(
        _: vk::VkDevice,
        _: *const vk::VkSemaphoreGetFdInfoKHR,
        out_fd: *mut c_int,
    ) -> vk::VkResult {
        let rc = OPAQUE_FD_RC.load(Ordering::SeqCst);
        if rc != vk::VK_SUCCESS {
            return rc;
        }
        if RETURN_NEG_FD.load(Ordering::SeqCst) != 0 {
            unsafe { *out_fd = -1 };
            return vk::VK_SUCCESS;
        }
        let mut fds = [-1 as c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        unsafe {
            libc::close(fds[1]);
            *out_fd = fds[0];
        }
        vk::VK_SUCCESS
    }

    unsafe extern "C" fn mock_queue_submit(
        _: vk::VkQueue,
        _: u32,
        _: *const vk::VkSubmitInfo,
        _: vk::VkFence,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_wait_idle(_: vk::VkDevice) -> vk::VkResult {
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

    let alloc = imp::GlxVkAllocator::new_for_test(
        mock_queue_submit,
        mock_create_sem,
        mock_destroy_sem,
        mock_get_sem_fd,
        mock_wait_idle,
        noop_destroy_inst,
        noop_destroy_dev,
        noop_create_img,
        noop_destroy_img,
        noop_get_reqs,
        noop_get_layout,
        noop_alloc_mem,
        noop_free_mem,
        noop_bind_mem,
        noop_get_mem_fd,
    );

    // 1. Failure on first vkCreateSemaphore returns None without destroying anything.
    CREATE_CALLS.store(0, Ordering::SeqCst);
    DESTROYED_SEMS.store(0, Ordering::SeqCst);
    FAIL_ON_CREATE_CALL.store(1, Ordering::SeqCst);
    assert!(unsafe { alloc.create_sync_relay() }.is_none());
    assert_eq!(DESTROYED_SEMS.load(Ordering::SeqCst), 0);

    // 2. Failure exporting OPAQUE_FD destroys the first semaphore cleanly.
    CREATE_CALLS.store(0, Ordering::SeqCst);
    DESTROYED_SEMS.store(0, Ordering::SeqCst);
    FAIL_ON_CREATE_CALL.store(0, Ordering::SeqCst);
    OPAQUE_FD_RC.store(vk::VK_ERROR_INITIALIZATION_FAILED, Ordering::SeqCst);
    assert!(unsafe { alloc.create_sync_relay() }.is_none());
    assert_eq!(DESTROYED_SEMS.load(Ordering::SeqCst), 1);

    // 3. Negative opaque_fd with VK_SUCCESS also cleans up the first semaphore.
    CREATE_CALLS.store(0, Ordering::SeqCst);
    DESTROYED_SEMS.store(0, Ordering::SeqCst);
    OPAQUE_FD_RC.store(vk::VK_SUCCESS, Ordering::SeqCst);
    RETURN_NEG_FD.store(1, Ordering::SeqCst);
    assert!(unsafe { alloc.create_sync_relay() }.is_none());
    assert_eq!(DESTROYED_SEMS.load(Ordering::SeqCst), 1);

    // 4. Failure on second vkCreateSemaphore closes the exported pipe fd and destroys sem 1.
    CREATE_CALLS.store(0, Ordering::SeqCst);
    DESTROYED_SEMS.store(0, Ordering::SeqCst);
    RETURN_NEG_FD.store(0, Ordering::SeqCst);
    FAIL_ON_CREATE_CALL.store(2, Ordering::SeqCst);
    assert!(unsafe { alloc.create_sync_relay() }.is_none());
    assert_eq!(DESTROYED_SEMS.load(Ordering::SeqCst), 1);
}

#[test]
fn validate_exported_planes_rejects_short_slices_and_secondary_plane_errors() {
    let tiled = 0x0200_0000_0000_0001u64;
    // Truncated offset or stride slices shorter than num_planes must fail safely.
    assert_eq!(
        validate_exported_planes(2, tiled, &[0], &[5120, 256], true),
        None
    );
    assert_eq!(
        validate_exported_planes(2, tiled, &[0, 4096], &[5120], true),
        None
    );
    // Negative offset or non-positive stride on a secondary plane must be rejected.
    assert_eq!(
        validate_exported_planes(2, tiled, &[0, -4], &[5120, 256], true),
        None
    );
    assert_eq!(
        validate_exported_planes(2, tiled, &[0, 4096], &[5120, 0], true),
        None
    );
    assert_eq!(
        validate_exported_planes(2, tiled, &[0, 4096], &[5120, -16], true),
        None
    );
}
