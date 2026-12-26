use super::*;
use peerparty_vk_proto::dmabuf::DmabufFormatModifiers;

#[test]
fn negotiate_modifiers_intersects_same_gpu_and_falls_back_on_mismatch() {
    let local = LocalModifierSupport {
        device_uuid: [0x11; 16],
        driver_uuid: [0x22; 16],
        formats: vec![(
            44,
            vec![
                (DRM_FORMAT_MOD_LINEAR, 1),
                (0x0200_0000_0000_0001, 1),
                (0x0200_0000_0000_0002, 2),
                (0x0200_0000_0000_0003, 1),
            ],
        )],
    };
    let host = DmabufHostCaps {
        device_uuid: [0x11; 16],
        driver_uuid: [0x22; 16],
        supports_modifiers: true,
        formats: vec![DmabufFormatModifiers {
            vk_format: 44,
            modifiers: vec![
                0x0200_0000_0000_0002,
                0x0200_0000_0000_0001,
                DRM_FORMAT_MOD_LINEAR,
            ],
        }],
    };

    assert_eq!(
        negotiate_modifiers(Some(&local), Some(&host), 44, false),
        vec![(0x0200_0000_0000_0001, 1), (0x0200_0000_0000_0002, 2)]
    );
    assert!(negotiate_modifiers(Some(&local), Some(&host), 44, true).is_empty());
    assert!(negotiate_modifiers(Some(&local), Some(&host), 37, false).is_empty());

    let mut other_gpu = host.clone();
    other_gpu.device_uuid = [0x99; 16];
    assert!(negotiate_modifiers(Some(&local), Some(&other_gpu), 44, false).is_empty());

    let mut no_mod = host;
    no_mod.supports_modifiers = false;
    assert!(negotiate_modifiers(Some(&local), Some(&no_mod), 44, false).is_empty());
}

#[test]
fn should_upgrade_on_late_host_caps_only_when_linear_before_caps_and_tiled_matches() {
    let local = LocalModifierSupport {
        device_uuid: [0x11; 16],
        driver_uuid: [0x22; 16],
        formats: vec![(
            44,
            vec![(DRM_FORMAT_MOD_LINEAR, 1), (0x0100_0000_0000_0004, 2)],
        )],
    };
    let host = DmabufHostCaps {
        device_uuid: [0x11; 16],
        driver_uuid: [0x22; 16],
        supports_modifiers: true,
        formats: vec![DmabufFormatModifiers {
            vk_format: 44,
            modifiers: vec![0x0100_0000_0000_0004, DRM_FORMAT_MOD_LINEAR],
        }],
    };

    // Early linear ring created before HostCaps arrived upgrades once matching caps arrive.
    assert!(should_upgrade_on_host_caps(
        false,
        true,
        false,
        Some(&local),
        Some(&host),
        44
    ));
    // Already negotiated with caps: never rebuild again.
    assert!(!should_upgrade_on_host_caps(
        true,
        true,
        false,
        Some(&local),
        Some(&host),
        44
    ));
    // No DRM modifier extension or forced linear after reject: never upgrade.
    assert!(!should_upgrade_on_host_caps(
        false,
        false,
        false,
        Some(&local),
        Some(&host),
        44
    ));
    assert!(!should_upgrade_on_host_caps(
        false,
        true,
        true,
        Some(&local),
        Some(&host),
        44
    ));
    // Caps not received yet or no mutually supported tiled modifier: stay linear.
    assert!(!should_upgrade_on_host_caps(
        false,
        true,
        false,
        Some(&local),
        None,
        44
    ));
    let mut other_gpu = host;
    other_gpu.device_uuid = [0x99; 16];
    assert!(!should_upgrade_on_host_caps(
        false,
        true,
        false,
        Some(&local),
        Some(&other_gpu),
        44
    ));
}

#[test]
fn close_fds_deduplicates_identical_raw_fds() {
    let mut fds = [-1 as c_int; 2];
    // SAFETY: `fds` is a valid two-element buffer for `pipe`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let r = fds[0];
    let w = fds[1];
    // Duplicate entries and negative placeholders must close each unique fd once.
    close_fds(&[r, r, -1, w, w]);
    // SAFETY: `fcntl(F_GETFD)` safely checks whether the descriptors were closed.
    assert_eq!(unsafe { libc::fcntl(r, libc::F_GETFD) }, -1);
    // SAFETY: `fcntl(F_GETFD)` safely checks whether the descriptors were closed.
    assert_eq!(unsafe { libc::fcntl(w, libc::F_GETFD) }, -1);
}

fn dummy_capture(queue_family: u32, cmd_pool: vk::VkCommandPool) -> SwapchainCapture {
    let slots = (0..SLOTS)
        .map(|i| CaptureSlot {
            image: (i + 1) as vk::VkImage,
            memory: (i + 10) as vk::VkDeviceMemory,
            cmd: (0x1000 + i) as vk::VkCommandBuffer,
            done_semaphore: (i + 20) as vk::VkSemaphore,
            export_fence: (i + 30) as vk::VkFence,
            sync: SlotSync::Ready,
            host_busy: false,
        })
        .collect();
    SwapchainCapture {
        generation: 1,
        width: 1280,
        height: 720,
        capture_vk_format: 44,
        queue_family,
        can_drm_mod: false,
        negotiated_with_caps: true,
        pending_linear_rebuild: false,
        has_external_fence_fd: false,
        cmd_pool,
        slots,
        seq: 0,
    }
}

#[test]
fn ensure_queue_family_is_noop_when_family_matches() {
    let mut cap = dummy_capture(1, 0xAA);
    let mut called = false;
    let res = cap.ensure_queue_family_with(1, |_, _| {
        called = true;
        None
    });
    assert_eq!(res, Ok(None));
    assert!(!called);
    assert_eq!(cap.queue_family, 1);
    assert_eq!(cap.cmd_pool, 0xAA);
    assert_eq!(cap.slots[0].cmd, 0x1000 as vk::VkCommandBuffer);
}

#[test]
fn ensure_queue_family_swaps_pool_and_cmds_and_retires_old_pool() {
    let mut cap = dummy_capture(0, 0xAA);
    let res = cap.ensure_queue_family_with(2, |qf, count| {
        assert_eq!(qf, 2);
        assert_eq!(count, SLOTS);
        let cmds = (0..count)
            .map(|i| (0x2000 + i) as vk::VkCommandBuffer)
            .collect();
        Some((0xBB, cmds))
    });
    assert_eq!(res, Ok(Some(0xAA)));
    assert_eq!(cap.queue_family, 2);
    assert_eq!(cap.cmd_pool, 0xBB);
    for (i, slot) in cap.slots.iter().enumerate() {
        assert_eq!(slot.cmd, (0x2000 + i) as vk::VkCommandBuffer);
    }
}

#[test]
fn ensure_queue_family_preserves_existing_state_on_alloc_failure() {
    let mut cap = dummy_capture(0, 0xAA);
    let res = cap.ensure_queue_family_with(3, |qf, count| {
        assert_eq!(qf, 3);
        assert_eq!(count, SLOTS);
        None
    });
    assert_eq!(res, Err(()));
    assert_eq!(cap.queue_family, 0);
    assert_eq!(cap.cmd_pool, 0xAA);
    for (i, slot) in cap.slots.iter().enumerate() {
        assert_eq!(slot.cmd, (0x1000 + i) as vk::VkCommandBuffer);
    }
}

#[test]
fn poll_retry_eintr_retries_transient_interrupts() {
    let mut calls = 0;
    let signaled = poll_retry_eintr(|| {
        calls += 1;
        if calls <= 2 {
            (-1, libc::EINTR)
        } else {
            (0, 0)
        }
    });
    assert!(!signaled);
    assert_eq!(calls, 3);

    let mut err_calls = 0;
    let failed = poll_retry_eintr(|| {
        err_calls += 1;
        (-1, libc::EBADF)
    });
    assert!(failed);
    assert_eq!(err_calls, 1);

    let mut ready_calls = 0;
    let ready = poll_retry_eintr(|| {
        ready_calls += 1;
        if ready_calls == 1 {
            (-1, libc::EINTR)
        } else {
            (1, 0)
        }
    });
    assert!(ready);
    assert_eq!(ready_calls, 2);
}

#[test]
fn poll_sync_fd_signaled_tracks_pipe_readiness() {
    let mut fds = [-1 as c_int; 2];
    // SAFETY: `fds` is a valid two-element buffer for `pipe`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let r = fds[0];
    let w = fds[1];
    assert!(!poll_sync_fd_signaled(r));
    let byte = 1u8;
    // SAFETY: `w` is an open pipe write end and `byte` is valid for 1 byte.
    assert_eq!(unsafe { libc::write(w, (&byte as *const u8).cast(), 1) }, 1);
    assert!(poll_sync_fd_signaled(r));
    close_fds(&[r, w]);
}
