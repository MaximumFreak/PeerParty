use super::*;

#[test]
fn fullscreen_only_values_are_made_windowed() {
    let v = windowed_values(Values {
        windowed: 0,
        refresh: 144,
        interval: 2,
        format: 23,
    });
    assert_eq!(
        v,
        Values {
            windowed: 1,
            refresh: 0,
            interval: 1,
            format: 0
        }
    );
    let v = windowed_values(Values {
        windowed: 0,
        refresh: 60,
        interval: 0x8000_0000,
        format: 22,
    });
    assert_eq!(
        (v.interval, v.format),
        (0x8000_0000, 22),
        "immediate and X8R8G8B8 stay"
    );
}

#[test]
fn device_lost_hresults_are_detected() {
    assert!(is_device_lost(D3DERR_DEVICELOST));
    assert!(is_device_lost(D3DERR_DEVICENOTRESET));
    assert!(!is_device_lost(0));
    assert!(!is_device_lost(0x0876_0868)); // S_PRESENT_OCCLUDED
}

#[test]
fn device_lost_state_transitions_on_present() {
    // Normal present stays healthy without releasing resources.
    assert_eq!(device_lost_after_present(false, 0), (false, false));
    // Device lost triggers lost state and resource release.
    assert_eq!(
        device_lost_after_present(false, D3DERR_DEVICELOST),
        (true, true)
    );
    // Repeated DEVICENOTRESET keeps lost state and ensures resources stay released.
    assert_eq!(
        device_lost_after_present(true, D3DERR_DEVICENOTRESET),
        (true, true)
    );
    // Non-lost error while already lost keeps lost state.
    assert_eq!(device_lost_after_present(true, -1), (true, false));
    // Successful present recovers from lost state.
    assert_eq!(device_lost_after_present(true, 0), (false, false));
}

#[test]
fn valid_locked_pitch_rejects_null_negative_and_narrow_pitches() {
    let buf = [0u8; 64];
    assert_eq!(valid_locked_pitch(std::ptr::null(), 64, 8), None);
    assert_eq!(valid_locked_pitch(buf.as_ptr(), 0, 8), None);
    assert_eq!(valid_locked_pitch(buf.as_ptr(), -16, 8), None);
    assert_eq!(valid_locked_pitch(buf.as_ptr(), 28, 8), None);
    assert_eq!(valid_locked_pitch(buf.as_ptr(), 32, 8), Some(32));
    assert_eq!(valid_locked_pitch(buf.as_ptr(), 64, 8), Some(64));
}

#[test]
fn secondary_swapchain_only_presents_before_implicit_swapchain() {
    assert!(should_present_swapchain(true, false));
    assert!(should_present_swapchain(true, true));
    assert!(should_present_swapchain(false, false));
    assert!(!should_present_swapchain(false, true));
}

#[test]
fn release_for_device_matches_owner_or_wildcard() {
    assert!(should_release_for_device(0x1000, 0));
    assert!(should_release_for_device(0x1000, 0x1000));
    assert!(!should_release_for_device(0x1000, 0x2000));
}

#[test]
fn implicit_presented_is_tracked_per_device() {
    let state = D3d9State::new();
    let dev_a = 0x1000;
    let dev_b = 0x2000;

    assert!(!state.has_implicit_presented(0));
    state.mark_implicit_presented(0);
    assert!(!state.has_implicit_presented(0));

    state.mark_implicit_presented(dev_a);
    assert!(state.has_implicit_presented(dev_a));
    assert!(!state.has_implicit_presented(dev_b));

    state.mark_implicit_presented(dev_b);
    state.clear_implicit_presented(dev_a);
    assert!(!state.has_implicit_presented(dev_a));
    assert!(state.has_implicit_presented(dev_b));

    for i in 1..=(MAX_IMPLICIT_DEVICES + 2) {
        state.mark_implicit_presented(0x10_000 + i);
    }
    let len = lock_ordered(
        &state.implicit_presented,
        LockLevel::Video,
        "video.d3d9.implicit_presented",
    )
    .len();
    assert!(len <= MAX_IMPLICIT_DEVICES, "bounded at {len}");
}

#[cfg(target_arch = "x86")]
#[test]
fn fpu_guard_restores_x87_precision_control() {
    fn read_cw() -> u16 {
        let mut cw: u16 = 0;
        // SAFETY: `fnstcw` writes the calling thread's 16-bit x87 control word to the
        // valid, aligned stack local `cw`.
        unsafe {
            core::arch::asm!("fnstcw [{}]", in(reg) &mut cw, options(nostack, preserves_flags));
        };
        cw
    }
    let before = read_cw();
    {
        let _guard = super::d3d9_install::FpuGuard::enter();
        // Clear precision control bits (bits 8..=9 -> 00 = 24-bit single precision),
        // as Direct3D 9 CreateDevice does without D3DCREATE_FPU_PRESERVE.
        let single = before & !0x0300;
        // SAFETY: `fldcw` loads a valid x87 control word derived from `read_cw()` while
        // `_guard` restores the original control word on scope exit.
        unsafe {
            core::arch::asm!("fldcw [{}]", in(reg) &single, options(nostack, preserves_flags));
        };
        assert_eq!(read_cw() & 0x0300, 0);
    }
    assert_eq!(
        read_cw(),
        before,
        "FpuGuard must restore the calling thread's x87 control word"
    );
}

#[test]
fn implicit_presented_evicts_oldest_fifo_at_capacity() {
    let state = super::D3d9State::new();
    for i in 1..=super::MAX_IMPLICIT_DEVICES {
        state.mark_implicit_presented(i);
    }
    assert!(state.has_implicit_presented(1));
    assert!(state.has_implicit_presented(super::MAX_IMPLICIT_DEVICES));

    let next = super::MAX_IMPLICIT_DEVICES + 1;
    state.mark_implicit_presented(next);
    assert!(!state.has_implicit_presented(1));
    assert!(state.has_implicit_presented(2));
    assert!(state.has_implicit_presented(super::MAX_IMPLICIT_DEVICES));
    assert!(state.has_implicit_presented(next));
}
