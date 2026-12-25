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
    let ok_frame = SwapSkipFrame {
        skip_enabled: true,
        captured_this_frame: true,
        vk_capture_active: false,
    };
    let ok_host = SwapSkipHost {
        dmabuf_active: true,
        compositor_live: true,
        pace_active: true,
    };
    let ok_state = SwapSkipState {
        size: dims,
        last_real_swap_size: Some(dims),
        skipped_since_real: 0,
    };
    // Steady-state captured frame with active DMA-BUF, live compositor, and pacer -> skip.
    assert!(should_skip_real_swap(ok_frame, ok_host, ok_state));
    // Opt-out env var -> do not skip.
    assert!(!should_skip_real_swap(
        SwapSkipFrame {
            skip_enabled: false,
            ..ok_frame
        },
        ok_host,
        ok_state,
    ));
    // Frame was not captured/published this swap -> do not skip.
    assert!(!should_skip_real_swap(
        SwapSkipFrame {
            captured_this_frame: false,
            ..ok_frame
        },
        ok_host,
        ok_state,
    ));
    // Lower Vulkan layer (e.g. Zink) active -> do not skip.
    assert!(!should_skip_real_swap(
        SwapSkipFrame {
            vk_capture_active: true,
            ..ok_frame
        },
        ok_host,
        ok_state,
    ));
    // Host DMA-BUF surface not active yet -> do not skip.
    assert!(!should_skip_real_swap(
        ok_frame,
        SwapSkipHost {
            dmabuf_active: false,
            ..ok_host
        },
        ok_state,
    ));
    // Compositor not live -> do not skip.
    assert!(!should_skip_real_swap(
        ok_frame,
        SwapSkipHost {
            compositor_live: false,
            ..ok_host
        },
        ok_state,
    ));
    // FramePacer not active -> do not skip (prevents VSync'd games from spinning uncapped).
    assert!(!should_skip_real_swap(
        ok_frame,
        SwapSkipHost {
            pace_active: false,
            ..ok_host
        },
        ok_state,
    ));
    // First frame or resize -> force real swap so DRI3/Wayland reallocates backbuffer.
    assert!(!should_skip_real_swap(
        ok_frame,
        ok_host,
        SwapSkipState {
            last_real_swap_size: None,
            ..ok_state
        },
    ));
    assert!(!should_skip_real_swap(
        ok_frame,
        ok_host,
        SwapSkipState {
            size: (1920, 1080),
            ..ok_state
        },
    ));
    assert!(!should_skip_real_swap(
        ok_frame,
        ok_host,
        SwapSkipState {
            size: (0, 720),
            last_real_swap_size: Some((0, 720)),
            ..ok_state
        },
    ));
    // Periodic keepalive: allow skipping frames 1..59, force real swap on 60th.
    assert!(should_skip_real_swap(
        ok_frame,
        ok_host,
        SwapSkipState {
            skipped_since_real: KEEPALIVE_SWAP_INTERVAL - 2,
            ..ok_state
        },
    ));
    assert!(!should_skip_real_swap(
        ok_frame,
        ok_host,
        SwapSkipState {
            skipped_since_real: KEEPALIVE_SWAP_INTERVAL - 1,
            ..ok_state
        },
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
        SwapSkipFrame {
            skip_enabled: true,
            captured_this_frame: true,
            vk_capture_active: false,
        },
        SwapSkipHost {
            dmabuf_active: true,
            compositor_live: true,
            pace_active: true,
        },
        SwapSkipState {
            size: (1280, 720),
            last_real_swap_size,
            skipped_since_real,
        },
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
#[path = "tests_sync_relay.rs"]
mod tests_sync_relay;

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
