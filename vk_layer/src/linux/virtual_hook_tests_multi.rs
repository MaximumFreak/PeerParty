use super::*;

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

    let state = make_full_mock_device(fake_dev, dispatch_key_val, mem_props, inner);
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
        // SAFETY: Calling hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc1) },
        vk::VK_SUCCESS
    );
    let mut info2 = info;
    info2.surface = 0x2222;
    assert_eq!(
        // SAFETY: Calling hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &info2, ptr::null(), &mut sc2) },
        vk::VK_SUCCESS
    );

    // Exhaust all SLOTS on sc2 (generation 2).
    for _ in 0..SLOTS {
        let mut idx = 0u32;
        assert_eq!(
            // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
            // SAFETY: Calling present hook with valid mock queue and present info.
            unsafe { queue_present_khr(fake_queue, &present_info) },
            vk::VK_SUCCESS
        );
    }
    let mut idx = 0u32;
    assert_eq!(
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
        unsafe { acquire_next_image_khr(fake_dev, sc1, 0, 0, 0, &mut idx) },
        vk::VK_SUCCESS
    );

    // sc2 MUST still see its Release and acquire slot 0 (not deadlock!).
    assert_eq!(
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
        unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx) },
        vk::VK_SUCCESS
    );
    assert_eq!(idx, 0);

    // Replacing sc1 via old_swapchain retires sc1.
    let mut info3 = info;
    info3.old_swapchain = sc1;
    let mut sc3: vk::VkSwapchainKHR = 0;
    assert_eq!(
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &info3, ptr::null(), &mut sc3) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
        unsafe { acquire_next_image_khr(fake_dev, sc1, 0, 0, 0, &mut idx) },
        vk::VK_ERROR_OUT_OF_DATE_KHR
    );

    // SAFETY: Destroying mock swapchains created in this test.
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

    let state = make_full_mock_device(fake_dev, dispatch_key_val, mem_props, inner);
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
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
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

    let state = make_full_mock_device(fake_dev, dispatch_key_val, mem_props, inner);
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
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &info_small, ptr::null(), &mut sc1) },
        vk::VK_SUCCESS
    );
    let mut acquired_idx = u32::MAX;
    assert_eq!(
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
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
        // SAFETY: Calling present hook with valid mock queue and present info.
        unsafe { queue_present_khr(fake_queue, &present_retired) },
        vk::VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(res, vk::VK_ERROR_OUT_OF_DATE_KHR);
    assert_eq!(env.next_present_calls(), 0);

    // Destroying retired sc1 keeps has_virtual_swapchain true while sc2 is active.
    // SAFETY: Destroying mock swapchain created in this test.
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
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
        // SAFETY: Calling present hook with valid mock queue and present info.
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
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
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
        // SAFETY: Calling create hook with valid mock device, info, and output pointer.
        unsafe { create_swapchain_khr(fake_dev, &info_recover, ptr::null(), &mut sc3) },
        vk::VK_SUCCESS
    );
    let mut idx3 = u32::MAX;
    assert_eq!(
        // SAFETY: Calling acquire hook with valid mock device and output pointer.
        unsafe { acquire_next_image_khr(fake_dev, sc3, 0, 0, 0, &mut idx3) },
        vk::VK_SUCCESS
    );
    assert_eq!(idx3, 0);

    // SAFETY: Destroying mock swapchains created in this test.
    unsafe {
        destroy_swapchain_khr(fake_dev, sc2, ptr::null());
        destroy_swapchain_khr(fake_dev, sc3, ptr::null());
    }
    assert!(!state.has_virtual_swapchain.load(Ordering::Acquire));
}
