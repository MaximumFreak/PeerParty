use super::*;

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
            // SAFETY: Caller passes at least `count` valid swapchain handles.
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
            // SAFETY: Caller passes a valid writable `VkGetLatencyMarkerInfoNV`.
            unsafe { (*info).timing_count = 7 };
        }
    }
    unsafe extern "C" fn mock_signal_sem(
        _: vk::VkDevice,
        info: *const vk::VkSemaphoreSignalInfo,
    ) -> vk::VkResult {
        SIGNAL_SEM_CALLS.fetch_add(1, Ordering::SeqCst);
        if !info.is_null() {
            // SAFETY: Caller passes a valid `VkSemaphoreSignalInfo`.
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
        pace_ring: OnceLock::new(),
        pace_active: AtomicBool::new(false),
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
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &sc_info, ptr::null(), &mut vsc) },
        vk::VK_SUCCESS
    );

    // Virtual swapchain: all optional hooks short-circuit without calling the ICD,
    // and get_latency_timings_nv zeroes timing_count (and tolerates null).
    assert_eq!(
        // SAFETY: Calling extension hooks with valid mock device and local pointers.
        unsafe { wait_for_present_khr(fake_dev, vsc, 1, 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        // SAFETY: Calling extension hook with valid mock device and null info.
        unsafe { wait_for_present2_khr(fake_dev, vsc, ptr::null()) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        // SAFETY: Calling extension hook with valid mock device.
        unsafe { set_swapchain_present_timing_queue_size_ext(fake_dev, vsc, 4) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        // SAFETY: Calling extension hook with valid mock device and null info.
        unsafe { set_latency_sleep_mode_nv(fake_dev, vsc, ptr::null()) },
        vk::VK_SUCCESS
    );
    // SAFETY: Calling extension hook with valid mock device and null info.
    unsafe { set_latency_marker_nv(fake_dev, vsc, ptr::null()) };
    let mut sleep_info = vk::VkLatencySleepInfoNV {
        s_type: 0,
        p_next: ptr::null(),
        signal_semaphore: 0xBEEF,
        value: 99,
    };
    assert_eq!(
        // SAFETY: Calling extension hook with valid mock device and local `sleep_info`.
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
        // SAFETY: Calling extension hook with valid mock device and writable outputs.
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
        // SAFETY: Calling extension hook with valid mock device and writable outputs.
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
        // SAFETY: Calling extension hook with valid mock device and local pointers.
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
        // SAFETY: Calling extension hook with valid mock device and local pointers.
        unsafe {
            get_calibrated_timestamps_khr(fake_dev, 1, &cal_info, ts.as_mut_ptr(), &mut max_dev)
        },
        vk::VK_SUCCESS
    );
    assert_eq!(ts[0], 0);
    assert_eq!(max_dev, 1);
    assert_eq!(
        // SAFETY: Calling extension hook with valid mock device and local pointers.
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
    // SAFETY: Calling extension hook with valid mock device and single-element pointers.
    unsafe { set_hdr_metadata_ext(fake_dev, 1, &vsc, &hdr_meta) };

    let mut timings = vk::VkGetLatencyMarkerInfoNV {
        s_type: 0,
        p_next: ptr::null(),
        timing_count: 42,
        p_timings: ptr::null_mut(),
    };
    // SAFETY: Calling extension hook with valid mock device and writable `timings`.
    unsafe { get_latency_timings_nv(fake_dev, vsc, &mut timings) };
    assert_eq!(timings.timing_count, 0);
    // SAFETY: Testing null tolerance of `get_latency_timings_nv`.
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
        // SAFETY: Calling extension hooks forwarding to test stubs.
        unsafe { wait_for_present_khr(fake_dev, real_sc, 1, 0) },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        // SAFETY: Calling extension hooks forwarding to test stubs.
        unsafe { wait_for_present2_khr(fake_dev, real_sc, ptr::null()) },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        // SAFETY: Calling extension hooks forwarding to test stubs.
        unsafe { set_swapchain_present_timing_queue_size_ext(fake_dev, real_sc, 4) },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        // SAFETY: Calling extension hooks forwarding to test stubs.
        unsafe {
            get_swapchain_timing_properties_ext(fake_dev, real_sc, &mut timing_props, &mut counter)
        },
        vk::VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        // SAFETY: Calling extension hooks forwarding to test stubs.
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
        // SAFETY: Calling extension hooks forwarding to test stubs.
        unsafe { get_past_presentation_timing_ext(fake_dev, &real_past_info, &mut past_props) },
        vk::VK_SUBOPTIMAL_KHR
    );
    let real_cal_info = vk::VkCalibratedTimestampInfoKHR {
        s_type: 0,
        p_next: ptr::null(),
        time_domain: 0,
    };
    assert_eq!(
        // SAFETY: Calling extension hooks forwarding to test stubs.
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
        // SAFETY: Calling extension hooks forwarding to test stubs.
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
    // SAFETY: Calling extension hook with two-element valid slices.
    unsafe { set_hdr_metadata_ext(fake_dev, 2, mixed_scs.as_ptr(), mixed_meta.as_ptr()) };
    assert_eq!(HDR_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(HDR_LAST_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(HDR_LAST_SC.load(Ordering::SeqCst), real_sc);

    assert_eq!(
        // SAFETY: Calling extension hooks forwarding to test stubs.
        unsafe { set_latency_sleep_mode_nv(fake_dev, real_sc, ptr::null()) },
        vk::VK_SUBOPTIMAL_KHR
    );
    // SAFETY: Calling extension hooks forwarding to test stubs.
    unsafe { set_latency_marker_nv(fake_dev, real_sc, ptr::null()) };
    assert_eq!(
        // SAFETY: Calling extension hooks forwarding to test stubs.
        unsafe { latency_sleep_nv(fake_dev, real_sc, &mut sleep_info) },
        vk::VK_SUBOPTIMAL_KHR
    );
    // SAFETY: Calling extension hooks forwarding to test stubs.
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

    // SAFETY: Destroying mock swapchain created in this test.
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
        pace_ring: OnceLock::new(),
        pace_active: AtomicBool::new(false),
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
        // SAFETY: Test caller passes valid null-terminated C strings.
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
        // SAFETY: Passing valid static C string and mock `gipa`.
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
        // SAFETY: Passing valid static C string and mock `gipa`.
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
    // SAFETY: Passing valid static C string and mock `gipa`.
    let cmd_draw = unsafe {
        resolve_instance_device_proc(inst, c"vkCmdDraw".as_ptr(), c"vkCmdDraw", true, mock_gipa)
    };
    assert_eq!(cmd_draw.map(|f| f as usize), Some(stub_addr));

    // When capture is disabled, capture-only swapchain hooks pass through to next_gipa.
    // SAFETY: Passing valid static C string and mock `gipa`.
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
