use std::time::Instant;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

use super::dxgi::should_replace_adapter;
use super::gpu::PlatformGpuSampler;
use super::tuning::{
    PowerThrottlingState, disable_background_throttling, power_throttling_exec_speed_opt_out_state,
    power_throttling_opt_out_state, priority_boost_throttling_state,
};
use super::{query_system_cpu_ticks, query_system_ram_mib};

#[test]
fn power_throttling_masks_opt_out_of_ecoqos_and_timer_resolution() {
    let full = power_throttling_opt_out_state();
    assert_eq!(std::mem::size_of::<PowerThrottlingState>(), 12);
    assert_eq!(full.version, 1);
    assert_eq!(full.control_mask, 0x1 | 0x4);
    assert_eq!(full.state_mask, 0);

    let fallback = power_throttling_exec_speed_opt_out_state();
    assert_eq!(fallback.version, 1);
    assert_eq!(fallback.control_mask, 0x1);
    assert_eq!(fallback.state_mask, 0);

    // Enabling priority boost applies the full opt-out mask; disabling priority boost
    // must return None so occluded split-screen panes are never re-throttled.
    assert_eq!(priority_boost_throttling_state(true), Some(full));
    assert_eq!(priority_boost_throttling_state(false), None);

    // Null handle is safely rejected without calling Win32.
    assert!(!disable_background_throttling(std::ptr::null_mut()));

    // Calling on the current process handle succeeds on Windows 10/11.
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that requires no closing.
    let cur = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
    assert!(disable_background_throttling(cur));
}

#[test]
fn adapter_selection_prefers_hardware_over_software_even_at_zero_vram() {
    assert!(should_replace_adapter(None, true, 0));
    // Hardware iGPU reporting 0 MiB dedicated VRAM must replace a software adapter.
    assert!(should_replace_adapter(Some((true, 0)), false, 0));
    // Software adapter must never replace a hardware adapter.
    assert!(!should_replace_adapter(Some((false, 0)), true, 4096));
    // Among hardware adapters, highest dedicated VRAM wins.
    assert!(should_replace_adapter(Some((false, 512)), false, 8192));
    assert!(!should_replace_adapter(Some((false, 8192)), false, 512));
}

#[test]
fn windows_system_cpu_and_d3dkmt_gpu_queries_succeed() {
    let c1 = query_system_cpu_ticks();
    assert!(c1.is_some(), "GetSystemTimes succeeded");
    let (ram_used, ram_total) = query_system_ram_mib();
    assert!(ram_total > 0 && ram_used <= ram_total);

    let mut sampler = PlatformGpuSampler::default();
    let pid = std::process::id();
    let t0 = Instant::now();
    let s1 = sampler.sample(&[pid], t0);
    std::thread::sleep(std::time::Duration::from_millis(80));
    let s2 = sampler.sample(&[pid], Instant::now());
    // On any Windows desktop/runner with a GPU adapter (even WARP/basic), sampling never panics.
    assert_eq!(
        s1.gpu_name, s2.gpu_name,
        "GPU adapter name must stay consistent across samples"
    );
    if let Some(pct) = s2.gpu_pct {
        assert!((0.0..=100.0).contains(&pct), "gpu_pct out of range: {pct}");
    }
    // A nonexistent PID must never emit a deceptive fake 0% GPU or 0 MiB VRAM reading.
    assert_eq!(sampler.process_gpu_pct(u32::MAX), None);
    assert_eq!(sampler.process_vram_mib(u32::MAX), None);
    // Opening our own process with PROCESS_QUERY_INFORMATION must succeed (required by D3DKMT).
    // SAFETY: `OpenProcess` takes plain integer flags and returns NULL on failure.
    let self_h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
    assert!(
        !self_h.is_null(),
        "OpenProcess(PROCESS_QUERY_INFORMATION) succeeded for current process"
    );
    // SAFETY: `self_h` is a valid owned handle returned by `OpenProcess` above.
    unsafe { CloseHandle(self_h) };
}
