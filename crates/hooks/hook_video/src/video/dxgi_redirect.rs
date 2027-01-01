//! Early DXGI/D3D11/D3D12 entry-point detours so the full DXGI hooks install
//! synchronously on the game's first factory or device creation call.

use std::sync::atomic::Ordering;

use super::super::E_FAIL;
use super::super::com::{self, Guid, SwapChainDesc};
use super::dxgi_state::{EARLY, STATE};
use super::dxgi_tables::{
    CreateDevice11, CreateDevice12, CreateDeviceAndSwap11, CreateFactory, CreateFactory2, HOOKS,
};
use crate::log;

/// Whether early DXGI/D3D11/D3D12 entry-point detours are armed and still waiting to
/// install the full DXGI hooks synchronously on the game's first factory/device call.
pub(in crate::video) fn has_early_redirect() -> bool {
    HOOKS.has_early_redirect() && !STATE.early_done.load(Ordering::Acquire)
}

/// Ensures all DXGI hooks (output mode enumeration, swap-chain creation, fullscreen
/// interception, present/resize, VRAM budget) are installed before the game's first
/// DXGI factory or D3D11/D3D12 device call returns.
pub(super) fn early_hooks() {
    if STATE.early_done.load(Ordering::Acquire) || EARLY.with(|e| e.get()) {
        return;
    }
    let _guard = super::super::FlagGuard::enter(&EARLY);
    if super::super::ensure_dxgi_hooks() {
        STATE.early_done.store(true, Ordering::Release);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory_hook(riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        HOOKS.create_factory.call_or(E_FAIL, |h| {
            // SAFETY: Forwards `CreateDXGIFactory` arguments verbatim to the original trampoline.
            unsafe { h.call(riid, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory1_hook(riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        HOOKS.create_factory1.call_or(E_FAIL, |h| {
            // SAFETY: Forwards `CreateDXGIFactory1` arguments verbatim to the original trampoline.
            unsafe { h.call(riid, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory2_hook(flags: u32, riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        HOOKS.create_factory2.call_or(E_FAIL, |h| {
            // SAFETY: Forwards `CreateDXGIFactory2` arguments verbatim to the original trampoline.
            unsafe { h.call(flags, riid, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn d3d11_create_device_hook(
        adapter: usize,
        driver_type: u32,
        software: usize,
        flags: u32,
        levels: *const u32,
        num_levels: u32,
        sdk_version: u32,
        device: *mut usize,
        feature_level: *mut u32,
        context: *mut usize,
    ) -> i32  {
        early_hooks();
        HOOKS.d3d11_create_dev.call_or(E_FAIL, |h| {
            // SAFETY: Forwards `D3D11CreateDevice` arguments verbatim to the original trampoline.
            unsafe {
                h.call(adapter, driver_type, software, flags, levels, num_levels, sdk_version, device, feature_level, context)
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn d3d11_create_device_and_swap_hook(
        adapter: usize,
        driver_type: u32,
        software: usize,
        flags: u32,
        levels: *const u32,
        num_levels: u32,
        sdk_version: u32,
        swap_desc: *const SwapChainDesc,
        swap_chain: *mut usize,
        device: *mut usize,
        feature_level: *mut u32,
        context: *mut usize,
    ) -> i32  {
        early_hooks();
        HOOKS.d3d11_create_dev_swap.call_or(E_FAIL, |h| {
            // SAFETY: Forwards `D3D11CreateDeviceAndSwapChain` arguments verbatim to the original trampoline.
            unsafe {
                h.call(adapter, driver_type, software, flags, levels, num_levels, sdk_version, swap_desc, swap_chain, device, feature_level, context)
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn d3d12_create_device_hook(
        adapter: usize,
        min_feature_level: u32,
        riid: *const Guid,
        device: *mut usize,
    ) -> i32 {
        if !STATE.early_done.load(Ordering::Acquire)
            && !EARLY.with(|e| e.get())
            && com::module("dxgi.dll").is_null()
        {
            let _ = com::load("dxgi.dll");
        }
        early_hooks();
        // Keep `EARLY` set across the real `D3D12CreateDevice` call so an internal
        // `CreateDXGIFactory*` callback can never re-enter `dxgi::install()` ->
        // `d3d12::install()` -> `D3D12CreateDevice` while D3D12's internal init lock
        // is held on this thread.
        let _guard = super::super::FlagGuard::enter(&EARLY);
        HOOKS.d3d12_create_dev.call_or(E_FAIL, |real| {
            // SAFETY: Forwards `D3D12CreateDevice` arguments verbatim to the original trampoline.
            unsafe { real.call(adapter, min_feature_level, riid, device) }
        })
    }
}

/// Called from `video::module_loaded` under the loader lock when `dxgi.dll`, `d3d11.dll`,
/// or `d3d12.dll` loads in a split-screen copy: arms lightweight entry-point detours so
/// the full DXGI hooks (`install`) go in synchronously before the game's first
/// factory/device call instead of racing an async background thread. Returns true when
/// entry-point detours are armed so `module_loaded` skips spawning the background
/// `peerparty-video` thread.
pub fn redirect(name: &str, module: windows_sys::Win32::Foundation::HMODULE) -> bool {
    if !(crate::window::in_pane() || crate::window::compositor_capture())
        || STATE.early_done.load(Ordering::Acquire)
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let (n, total) = match lower.as_str() {
        "dxgi.dll" => {
            let a0 = com::proc(module, c"CreateDXGIFactory");
            let a1 = com::proc(module, c"CreateDXGIFactory1").filter(|&a| Some(a) != a0);
            let a2 = com::proc(module, c"CreateDXGIFactory2")
                .filter(|&a| Some(a) != a0 && Some(a) != a1);
            let count = || {
                usize::from(HOOKS.create_factory.get().is_some_and(|h| h.is_enabled()))
                    + usize::from(HOOKS.create_factory1.get().is_some_and(|h| h.is_enabled()))
                    + usize::from(HOOKS.create_factory2.get().is_some_and(|h| h.is_enabled()))
            };
            let before = count();
            crate::sys::detour::batch(|| {
                if let Some(a) = a0 {
                    // SAFETY: `a` is the `CreateDXGIFactory` export matching `CreateFactory`.
                    let _ = unsafe {
                        HOOKS.create_factory.try_arm_at_batched(
                            a,
                            create_factory_hook as CreateFactory,
                            "video",
                            "CreateDXGIFactory",
                            true,
                        )
                    };
                }
                if let Some(a) = a1 {
                    // SAFETY: `a` is the `CreateDXGIFactory1` export matching `CreateFactory`.
                    let _ = unsafe {
                        HOOKS.create_factory1.try_arm_at_batched(
                            a,
                            create_factory1_hook as CreateFactory,
                            "video",
                            "CreateDXGIFactory1",
                            true,
                        )
                    };
                }
                if let Some(a) = a2 {
                    // SAFETY: `a` is the `CreateDXGIFactory2` export matching `CreateFactory2`.
                    let _ = unsafe {
                        HOOKS.create_factory2.try_arm_at_batched(
                            a,
                            create_factory2_hook as CreateFactory2,
                            "video",
                            "CreateDXGIFactory2",
                            true,
                        )
                    };
                }
            });
            (count().saturating_sub(before), 3)
        }
        "d3d11.dll" => {
            let a0 = com::proc(module, c"D3D11CreateDevice");
            let a1 = com::proc(module, c"D3D11CreateDeviceAndSwapChain").filter(|&a| Some(a) != a0);
            let count = || {
                usize::from(HOOKS.d3d11_create_dev.get().is_some_and(|h| h.is_enabled()))
                    + usize::from(
                        HOOKS
                            .d3d11_create_dev_swap
                            .get()
                            .is_some_and(|h| h.is_enabled()),
                    )
            };
            let before = count();
            crate::sys::detour::batch(|| {
                if let Some(a) = a0 {
                    // SAFETY: `a` is the `D3D11CreateDevice` export matching `CreateDevice11`.
                    let _ = unsafe {
                        HOOKS.d3d11_create_dev.try_arm_at_batched(
                            a,
                            d3d11_create_device_hook as CreateDevice11,
                            "video",
                            "D3D11CreateDevice",
                            true,
                        )
                    };
                }
                if let Some(a) = a1 {
                    // SAFETY: `a` is the `D3D11CreateDeviceAndSwapChain` export matching `CreateDeviceAndSwap11`.
                    let _ = unsafe {
                        HOOKS.d3d11_create_dev_swap.try_arm_at_batched(
                            a,
                            d3d11_create_device_and_swap_hook as CreateDeviceAndSwap11,
                            "video",
                            "D3D11CreateDeviceAndSwapChain",
                            true,
                        )
                    };
                }
            });
            (count().saturating_sub(before), 2)
        }
        "d3d12.dll" => {
            let a0 = com::proc(module, c"D3D12CreateDevice");
            let before = usize::from(HOOKS.d3d12_create_dev.get().is_some_and(|h| h.is_enabled()));
            crate::sys::detour::batch(|| {
                if let Some(a) = a0 {
                    // SAFETY: `a` is the `D3D12CreateDevice` export matching `CreateDevice12`.
                    let _ = unsafe {
                        HOOKS.d3d12_create_dev.try_arm_at_batched(
                            a,
                            d3d12_create_device_hook as CreateDevice12,
                            "video",
                            "D3D12CreateDevice",
                            true,
                        )
                    };
                }
            });
            let after = usize::from(HOOKS.d3d12_create_dev.get().is_some_and(|h| h.is_enabled()));
            (after.saturating_sub(before), 1)
        }
        _ => return HOOKS.has_early_redirect(),
    };
    if n > 0 {
        log!(
            "video: {name} loaded in a split-screen copy: {n} of {total} entry point(s) hooked; DXGI hooks go in before the game's first factory/device call"
        );
    }
    HOOKS.has_early_redirect()
}
