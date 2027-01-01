//! Native Linux Vulkan implicit capture layer (`libpeerparty_vk_layer.so`) for
//! PeerParty's zero-copy DMA-BUF split-screen frame sharing.
//!
//! When `PEERPARTY_VK_LAYER=1` and `PEERPARTY_DMABUF_SOCK` are set, the layer intercepts
//! swapchain creation and presentation to copy each presented frame into a ring of
//! DMA-BUF-exported linear `VkImage`s and hand them to the Linux host compositor over a
//! Unix domain socket (`SCM_RIGHTS`). When inactive or on any error, every hook fails
//! open as a transparent pass-through and never panics across C FFI.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]
#![cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, unused_imports, reason = "used only on Linux targets")
)]

pub(crate) mod ffi;
pub(crate) mod gl;
pub(crate) mod vk;
pub(crate) mod vram;

#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod ipc;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod pace;
#[cfg(target_os = "linux")]
pub(crate) mod sync;
#[cfg(target_os = "linux")]
mod virtual_swapchain;

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use peerparty_protocol::env;

/// Count of currently live Vulkan capture swapchains (virtual or real) in this process.
/// When > 0, the preloaded OpenGL capture hooks pass through to avoid double-capturing
/// GL-over-Vulkan translation layers (e.g. Mesa Zink) while still allowing GL capture if
/// Vulkan only probed and destroyed a temporary swapchain.
static VK_ACTIVE_SWAPCHAINS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_INTERNAL_VK_ALLOC: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn inc_vk_capture_swapchains() {
    VK_ACTIVE_SWAPCHAINS.fetch_add(1, Ordering::AcqRel);
}

pub(crate) fn dec_vk_capture_swapchains(count: usize) {
    if count == 0 {
        return;
    }
    let _ = VK_ACTIVE_SWAPCHAINS.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        Some(cur.saturating_sub(count))
    });
}

pub(crate) fn vk_capture_active() -> bool {
    VK_ACTIVE_SWAPCHAINS.load(Ordering::Acquire) > 0
}

pub(crate) fn in_internal_vk_alloc() -> bool {
    IN_INTERNAL_VK_ALLOC.with(Cell::get)
}

pub(crate) fn with_internal_vk_alloc<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_INTERNAL_VK_ALLOC.with(|flag| flag.set(self.0));
        }
    }
    let prev = IN_INTERNAL_VK_ALLOC.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

fn check_enabled(vk_layer: Option<&str>, dmabuf_sock: Option<&str>) -> bool {
    vk_layer.is_some_and(|v| v.trim() == "1") && dmabuf_sock.is_some_and(|s| !s.trim().is_empty())
}

/// Returns `true` when `PEERPARTY_VK_LAYER=1` and `PEERPARTY_DMABUF_SOCK` is non-empty.
pub fn is_layer_enabled() -> bool {
    let layer = std::env::var(env::VK_LAYER).ok();
    let sock = std::env::var(env::DMABUF_SOCK).ok();
    check_enabled(layer.as_deref(), sock.as_deref())
}

#[cfg(target_os = "linux")]
pub use gl::imp::{
    eglDestroyContext, eglGetProcAddress, eglSwapBuffers, glXDestroyContext, glXGetProcAddress,
    glXGetProcAddressARB, glXSwapBuffers,
};
#[cfg(target_os = "linux")]
pub use linux::{
    peerparty_vkGetDeviceProcAddr, peerparty_vkGetInstanceProcAddr,
    peerparty_vkNegotiateLoaderLayerInterfaceVersion,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_activation_requires_flag_and_socket_path() {
        assert!(!check_enabled(None, None));
        assert!(!check_enabled(Some("1"), None));
        assert!(!check_enabled(Some("1"), Some("")));
        assert!(!check_enabled(Some("1"), Some("   ")));
        assert!(!check_enabled(Some("0"), Some("/tmp/pp.sock")));
        assert!(!check_enabled(Some("true"), Some("/tmp/pp.sock")));
        assert!(check_enabled(Some("1"), Some("/tmp/pp.sock")));
        assert!(check_enabled(Some(" 1 "), Some("/run/user/1000/pp.sock")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn negotiate_loader_layer_interface_version_contract() {
        use std::ptr;

        assert_eq!(
            // SAFETY: Passing null explicitly tests the layer's null-pointer guard.
            unsafe { peerparty_vkNegotiateLoaderLayerInterfaceVersion(ptr::null_mut()) },
            vk::VK_ERROR_INITIALIZATION_FAILED
        );

        let mut bad = vk::VkNegotiateLayerInterface {
            s_type: 999,
            p_next: ptr::null_mut(),
            loader_layer_interface_version: 2,
            pfn_get_instance_proc_addr: None,
            pfn_get_device_proc_addr: None,
            pfn_get_physical_device_proc_addr: None,
        };
        assert_eq!(
            // SAFETY: `bad` is a valid, exclusively borrowed `VkNegotiateLayerInterface`.
            unsafe { peerparty_vkNegotiateLoaderLayerInterfaceVersion(&mut bad) },
            vk::VK_ERROR_INITIALIZATION_FAILED
        );

        let mut iface = vk::VkNegotiateLayerInterface {
            s_type: vk::LAYER_NEGOTIATE_INTERFACE_STRUCT,
            p_next: ptr::null_mut(),
            loader_layer_interface_version: 3,
            pfn_get_instance_proc_addr: None,
            pfn_get_device_proc_addr: None,
            pfn_get_physical_device_proc_addr: None,
        };
        assert_eq!(
            // SAFETY: `iface` is a valid, exclusively borrowed `VkNegotiateLayerInterface`.
            unsafe { peerparty_vkNegotiateLoaderLayerInterfaceVersion(&mut iface) },
            vk::VK_SUCCESS
        );
        assert_eq!(
            iface.loader_layer_interface_version,
            vk::CURRENT_LOADER_LAYER_INTERFACE_VERSION
        );
        assert!(iface.pfn_get_instance_proc_addr.is_some());
        assert!(iface.pfn_get_device_proc_addr.is_some());
        assert!(iface.pfn_get_physical_device_proc_addr.is_none());

        assert!(
            // SAFETY: Static C string literals are NUL-terminated and live for `'static`; null instance is valid per Vulkan spec.
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateInstance".as_ptr())
            }
            .is_some()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkGetInstanceProcAddr".as_ptr())
            }
            .is_some()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkDestroyInstance".as_ptr())
            }
            .is_none()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe { peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateDevice".as_ptr()) }
                .is_none()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkGetDeviceProcAddr".as_ptr())
            }
            .is_none()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkDestroyDevice".as_ptr())
            }
            .is_none()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkQueuePresentKHR".as_ptr())
            }
            .is_none()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateSwapchainKHR".as_ptr())
            }
            .is_none()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null instance is allowed by Vulkan spec.
            unsafe { peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkDoesNotExist".as_ptr()) }
                .is_none()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null device is checked before dereference.
            unsafe {
                peerparty_vkGetDeviceProcAddr(ptr::null_mut(), c"vkGetDeviceProcAddr".as_ptr())
            }
            .is_some()
        );
        assert!(
            // SAFETY: Static C string literal is NUL-terminated and null device is checked before dereference.
            unsafe { peerparty_vkGetDeviceProcAddr(ptr::null_mut(), c"vkDoesNotExist".as_ptr()) }
                .is_none()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mutex_recovers_after_panic() {
        let m = std::sync::Arc::new(sync::Mutex::new(1u32));
        let m2 = std::sync::Arc::clone(&m);
        assert!(
            std::thread::spawn(move || {
                let mut g = m2.lock();
                *g = 2;
                panic!("simulated panic while holding lock");
            })
            .join()
            .is_err()
        );
        assert_eq!(*m.lock(), 2);
    }
}
