use std::ffi::c_void;
use std::sync::atomic::Ordering;

use peerparty_base::com::{ComPtr, IUnknown};
use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, ReleaseSemaphore};

use super::{
    Backend, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, E_INVALIDARG, E_NOINTERFACE,
    IID_IDXGIDEVICESUBOBJECT, IID_IDXGIOBJECT, IID_IDXGISWAPCHAIN, IID_IDXGISWAPCHAIN1,
    IID_IDXGISWAPCHAIN2, IID_IDXGISWAPCHAIN4, IID_IUNKNOWN, PrivateData, S_OK, SwapChainDesc1,
    VirtualSwapChainCom, d3d11_get_buffer_slot, find_containing_output, is_bitblt_swap_effect,
    supports_color_space, unregister_active,
};
use crate::log;
use crate::video::com::{Guid, IID_IDXGISWAPCHAIN3};
use crate::video::d3d12;
use crate::video::dxgi::SwapChainDesc;
use crate::video::fullscreen::{FullscreenDesc, ModeDesc};

#[path = "com_traits.rs"]
mod com_traits;
#[cfg(test)]
pub(super) use com_traits::base_guid;
pub(super) use com_traits::{
    ComPtrExt, D3d11DeviceVscExt, D3d12CommandQueueExt, D3d12DeviceVscExt, DxgiAdapter1Ext,
    DxgiFactory1VscExt, FenceExt, FenceInterface, ID3D12CommandQueue, ID3D12Fence, ID3D12Resource,
    IDXGIOutput, SharedFence, query_d3d11_device,
};

#[cfg(test)]
#[path = "test_com.rs"]
pub(super) mod test_com;

#[path = "present.rs"]
mod present;
use present::{present_impl, resize_impl};

/// `DXGI_FRAME_STATISTICS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FrameStatistics {
    present_count: u32,
    present_refresh_count: u32,
    sync_refresh_count: u32,
    sync_qpc_time: i64,
    sync_gpu_time: i64,
}

const _: () = assert!(std::mem::size_of::<FrameStatistics>() == 32);
const _: () = assert!(std::mem::offset_of!(FrameStatistics, sync_qpc_time) == 16);

/// Declares a `#[repr(C)]` COM vtable struct, its static instance, and a compile-time slot-count
/// assertion in a single table so slot order, ABI signatures, and handler bindings stay in lockstep.
macro_rules! com_vtable {
    (
        $(#[$meta:meta])*
        $vis:vis struct $vtbl:ident (static $table:ident, slots = $slots:expr) {
            $($field:ident : $handler:ident => ($($arg_ty:ty),* $(,)?) -> $ret:ty),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[repr(C)]
        $vis struct $vtbl {
            $($vis $field: unsafe extern "system" fn($($arg_ty),*) -> $ret,)*
        }

        const _: () = assert!(
            ::std::mem::size_of::<$vtbl>() == ($slots) * ::std::mem::size_of::<usize>()
        );

        $vis static $table: $vtbl = $vtbl {
            $($field: $handler,)*
        };
    };
}

com_vtable! {
    /// Full 41-slot COM vtable for `IDXGISwapChain4` (`IUnknown` -> `IDXGIObject` ->
    /// `IDXGIDeviceSubObject` -> `IDXGISwapChain` -> `1` -> `2` -> `3` -> `4`).
    pub(super) struct SwapChain4Vtbl (static VTABLE, slots = 41) {
        // IUnknown (0..=2)
        query_interface: vsc_query_interface => (usize, *const Guid, *mut usize) -> i32,
        add_ref: vsc_add_ref => (usize) -> u32,
        release: vsc_release => (usize) -> u32,
        // IDXGIObject (3..=6)
        set_private_data: vsc_set_private_data => (usize, *const Guid, u32, *const c_void) -> i32,
        set_private_data_interface: vsc_set_private_data_interface => (usize, *const Guid, usize) -> i32,
        get_private_data: vsc_get_private_data => (usize, *const Guid, *mut u32, *mut c_void) -> i32,
        get_parent: vsc_get_parent => (usize, *const Guid, *mut usize) -> i32,
        // IDXGIDeviceSubObject (7)
        get_device: vsc_get_device => (usize, *const Guid, *mut usize) -> i32,
        // IDXGISwapChain (8..=17)
        present: vsc_present => (usize, u32, u32) -> i32,
        get_buffer: vsc_get_buffer => (usize, u32, *const Guid, *mut usize) -> i32,
        set_fullscreen_state: vsc_set_fullscreen_state => (usize, i32, usize) -> i32,
        get_fullscreen_state: vsc_get_fullscreen_state => (usize, *mut i32, *mut usize) -> i32,
        get_desc: vsc_get_desc => (usize, *mut SwapChainDesc) -> i32,
        resize_buffers: vsc_resize_buffers => (usize, u32, u32, u32, u32, u32) -> i32,
        resize_target: vsc_resize_target => (usize, *const ModeDesc) -> i32,
        get_containing_output: vsc_get_containing_output => (usize, *mut usize) -> i32,
        get_frame_statistics: vsc_get_frame_statistics => (usize, *mut FrameStatistics) -> i32,
        get_last_present_count: vsc_get_last_present_count => (usize, *mut u32) -> i32,
        // IDXGISwapChain1 (18..=28)
        get_desc1: vsc_get_desc1 => (usize, *mut SwapChainDesc1) -> i32,
        get_fullscreen_desc: vsc_get_fullscreen_desc => (usize, *mut FullscreenDesc) -> i32,
        get_hwnd: vsc_get_hwnd => (usize, *mut usize) -> i32,
        get_core_window: vsc_get_core_window => (usize, *const Guid, *mut usize) -> i32,
        present1: vsc_present1 => (usize, u32, u32, usize) -> i32,
        is_temporary_mono_supported: vsc_is_temporary_mono_supported => (usize) -> i32,
        get_restrict_to_output: vsc_get_restrict_to_output => (usize, *mut usize) -> i32,
        set_background_color: vsc_set_background_color => (usize, *const [f32; 4]) -> i32,
        get_background_color: vsc_get_background_color => (usize, *mut [f32; 4]) -> i32,
        set_rotation: vsc_set_rotation => (usize, u32) -> i32,
        get_rotation: vsc_get_rotation => (usize, *mut u32) -> i32,
        // IDXGISwapChain2 (29..=35)
        set_source_size: vsc_set_source_size => (usize, u32, u32) -> i32,
        get_source_size: vsc_get_source_size => (usize, *mut u32, *mut u32) -> i32,
        set_maximum_frame_latency: vsc_set_maximum_frame_latency => (usize, u32) -> i32,
        get_maximum_frame_latency: vsc_get_maximum_frame_latency => (usize, *mut u32) -> i32,
        get_frame_latency_waitable_object: vsc_get_frame_latency_waitable_object => (usize) -> HANDLE,
        set_matrix_transform: vsc_set_matrix_transform => (usize, *const [f32; 6]) -> i32,
        get_matrix_transform: vsc_get_matrix_transform => (usize, *mut [f32; 6]) -> i32,
        // IDXGISwapChain3 (36..=39)
        get_current_back_buffer_index: vsc_get_current_back_buffer_index => (usize) -> u32,
        check_color_space_support: vsc_check_color_space_support => (usize, u32, *mut u32) -> i32,
        set_color_space1: vsc_set_color_space1 => (usize, u32) -> i32,
        resize_buffers1: vsc_resize_buffers1 => (usize, u32, u32, u32, u32, u32, *const u32, *const usize) -> i32,
        // IDXGISwapChain4 (40)
        set_hdr_meta_data: vsc_set_hdr_meta_data => (usize, u32, u32, *const c_void) -> i32,
    }
}

/// Generates `ffi_fn!`-guarded `extern "system"` COM shims for forwarding trampolines,
/// constant/error stubs, locked field getters/setters, and inner-COM `QueryInterface` forwarders.
macro_rules! vsc_shims {
    (fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr; $($rest:tt)*) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn $name($($arg: $ty),*) -> $ret {
                $body
            }
        }
        vsc_shims!($($rest)*);
    };
    (null_out fn $name:ident($($arg:ident: $ty:ty),* ; $out:ident: *mut usize) -> i32 => $hr:expr; $($rest:tt)*) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn $name($($arg: $ty,)* $out: *mut usize) -> i32 {
                if !$out.is_null() {
                    // SAFETY: `$out` is checked non-null and is a COM out-pointer for the call.
                    unsafe { *$out = 0 };
                }
                $hr
            }
        }
        vsc_shims!($($rest)*);
    };
    (get fn $name:ident -> $field:ident : $ty:ty; $($rest:tt)*) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn $name(this: usize, out: *mut $ty) -> i32 {
                if out.is_null() {
                    return E_INVALIDARG;
                }
                // SAFETY: `this` is the COM `this` pointer from the vtable entry.
                let Some(com) = (unsafe { as_com(this) }) else {
                    return E_INVALIDARG;
                };
                // SAFETY: `out` is checked non-null and writable for one `$ty`.
                unsafe { *out = crate::sys::lock(&com.inner).$field };
                S_OK
            }
        }
        vsc_shims!($($rest)*);
    };
    (set_ptr fn $name:ident -> $field:ident : $ty:ty; $($rest:tt)*) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn $name(this: usize, val: *const $ty) -> i32 {
                if val.is_null() {
                    return E_INVALIDARG;
                }
                // SAFETY: `this` is the COM `this` pointer from the vtable entry.
                let Some(com) = (unsafe { as_com(this) }) else {
                    return E_INVALIDARG;
                };
                // SAFETY: `val` is checked non-null and readable for one `$ty`.
                crate::sys::lock(&com.inner).$field = unsafe { *val };
                S_OK
            }
        }
        vsc_shims!($($rest)*);
    };
    (set_val fn $name:ident -> $field:ident : $ty:ty; $($rest:tt)*) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn $name(this: usize, val: $ty) -> i32 {
                // SAFETY: `this` is the COM `this` pointer from the vtable entry.
                let Some(com) = (unsafe { as_com(this) }) else {
                    return E_INVALIDARG;
                };
                crate::sys::lock(&com.inner).$field = val;
                S_OK
            }
        }
        vsc_shims!($($rest)*);
    };
    (query_inner fn $name:ident -> $field:ident; $($rest:tt)*) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn $name(this: usize, riid: *const Guid, out: *mut usize) -> i32 {
                if riid.is_null() || out.is_null() {
                    return E_INVALIDARG;
                }
                // SAFETY: `out` is checked non-null and is a COM out-pointer.
                unsafe { *out = 0 };
                // SAFETY: `this` is the COM `this` pointer from the vtable entry.
                let Some(com) = (unsafe { as_com(this) }) else {
                    return E_INVALIDARG;
                };
                let Some(obj) = crate::sys::lock(&com.inner).$field.clone() else {
                    return E_NOINTERFACE;
                };
                // SAFETY: `riid` is checked non-null and points to a `Guid`.
                let iid = unsafe { *riid };
                obj.query_raw(&iid, out)
            }
        }
        vsc_shims!($($rest)*);
    };
    () => {};
}

/// # Safety
/// If `this != 0`, it must be a valid pointer to a live `VirtualSwapChainCom` allocation
/// that remains valid for lifetime `'a`.
#[inline]
pub(super) unsafe fn as_com<'a>(this: usize) -> Option<&'a VirtualSwapChainCom> {
    if this == 0 {
        None
    } else {
        // SAFETY: Caller guarantees `this` points to a live `VirtualSwapChainCom` for `'a`.
        Some(unsafe { &*(this as *const VirtualSwapChainCom) })
    }
}

fn supports_iid(iid: &Guid) -> bool {
    *iid == IID_IUNKNOWN
        || *iid == IID_IDXGIOBJECT
        || *iid == IID_IDXGIDEVICESUBOBJECT
        || *iid == IID_IDXGISWAPCHAIN
        || *iid == IID_IDXGISWAPCHAIN1
        || *iid == IID_IDXGISWAPCHAIN2
        || *iid == IID_IDXGISWAPCHAIN3
        || *iid == IID_IDXGISWAPCHAIN4
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_query_interface(this: usize, riid: *const Guid, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `out` is checked non-null and is a COM out-pointer.
        unsafe { *out = 0 };
        if riid.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        // SAFETY: `riid` is checked non-null and points to a `Guid`.
        let iid = unsafe { *riid };
        if supports_iid(&iid) {
            com.refcount.fetch_add(1, Ordering::Relaxed);
            // SAFETY: `out` is checked non-null and receives the returned COM interface pointer.
            unsafe { *out = this };
            S_OK
        } else {
            E_NOINTERFACE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_add_ref(this: usize) -> u32 {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return 0;
        };
        com.refcount.fetch_add(1, Ordering::Relaxed) + 1
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_release(this: usize) -> u32 {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return 0;
        };
        let prev = com.refcount.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            unregister_active(this);
            crate::video::dxgi::forget(this);
            crate::video::fullscreen::forget_swap(this);
            d3d12::forget_swap(this);
            // SAFETY: `prev == 1` with `AcqRel` + `Acquire` fence guarantees this is the last
            // reference to the `Box<VirtualSwapChainCom>` allocation created via `Box::into_raw`.
            unsafe { drop(Box::from_raw(this as *mut VirtualSwapChainCom)) };
            0
        } else {
            prev.saturating_sub(1)
        }
    }
}

const E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;
const MAX_PRIVATE_DATA_ENTRIES: usize = 128;

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_private_data(this: usize, name: *const Guid, size: u32, data: *const c_void) -> i32 {
        if name.is_null() || (size > 0 && data.is_null()) {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        // SAFETY: `name` is checked non-null and points to a `Guid`.
        let key = unsafe { *name };
        const MAX_PRIVATE_DATA_BYTES: usize = 1024 * 1024;
        let bytes = if size > 0 {
            let len = size as usize;
            if len > MAX_PRIVATE_DATA_BYTES || !crate::sys::win::readable(data as usize, len) {
                return E_INVALIDARG;
            }
            // SAFETY: `data` is non-null, `len <= MAX_PRIVATE_DATA_BYTES`, and `readable` succeeded.
            let Some(slice) = (unsafe {
                crate::sys::ffi::bounded_bytes(data.cast::<u8>(), len, MAX_PRIVATE_DATA_BYTES)
            }) else {
                return E_INVALIDARG;
            };
            Some(slice.to_vec())
        } else {
            None
        };
        let (hr, removed) = {
            let mut inner = crate::sys::lock(&com.inner);
            let pos = inner.private_data.iter().position(|(k, _)| *k == key);
            if pos.is_none()
                && bytes.is_some()
                && inner.private_data.len() >= MAX_PRIVATE_DATA_ENTRIES
            {
                (E_OUTOFMEMORY, None)
            } else {
                let old = pos.map(|idx| inner.private_data.swap_remove(idx));
                if let Some(bytes) = bytes {
                    inner.private_data.push((key, PrivateData::Bytes(bytes)));
                }
                (S_OK, old)
            }
        };
        drop(removed);
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_private_data_interface(this: usize, name: *const Guid, unk: usize) -> i32 {
        if name.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        // SAFETY: `name` is checked non-null and points to a `Guid`.
        let key = unsafe { *name };
        // SAFETY: `unk` is a caller-supplied `IUnknown*` (or 0); `from_borrowed` calls `AddRef`.
        let new_unk = unsafe { ComPtr::<IUnknown>::from_borrowed(unk) };
        let (hr, removed, rejected) = {
            let mut inner = crate::sys::lock(&com.inner);
            let pos = inner.private_data.iter().position(|(k, _)| *k == key);
            if pos.is_none()
                && new_unk.is_some()
                && inner.private_data.len() >= MAX_PRIVATE_DATA_ENTRIES
            {
                (E_OUTOFMEMORY, None, new_unk)
            } else {
                let old = pos.map(|idx| inner.private_data.swap_remove(idx));
                if let Some(unk_ptr) = new_unk {
                    inner.private_data.push((key, PrivateData::Interface(unk_ptr)));
                }
                (S_OK, old, None)
            }
        };
        drop((removed, rejected));
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_private_data(this: usize, name: *const Guid, p_size: *mut u32, data: *mut c_void) -> i32 {
        if name.is_null() || p_size.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        // SAFETY: `name` is checked non-null and points to a `Guid`.
        let key = unsafe { *name };
        let raw_unk = {
            let inner = crate::sys::lock(&com.inner);
            let Some((_, entry)) = inner.private_data.iter().find(|(k, _)| *k == key) else {
                return DXGI_ERROR_NOT_FOUND;
            };
            match entry {
                PrivateData::Bytes(bytes) => {
                    let needed = bytes.len() as u32;
                    if data.is_null() {
                        // SAFETY: `p_size` is checked non-null.
                        unsafe { *p_size = needed };
                        return S_OK;
                    }
                    // SAFETY: `p_size` is checked non-null and readable/writable.
                    let cap = unsafe { *p_size };
                    // SAFETY: `p_size` is checked non-null.
                    unsafe { *p_size = needed };
                    if cap < needed {
                        return DXGI_ERROR_MORE_DATA;
                    }
                    if !bytes.is_empty() {
                        // SAFETY: `data` is non-null with capacity `cap >= needed == bytes.len()`.
                        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len()) };
                    }
                    return S_OK;
                }
                PrivateData::Interface(unk) => {
                    let needed = std::mem::size_of::<usize>() as u32;
                    if data.is_null() {
                        // SAFETY: `p_size` is checked non-null.
                        unsafe { *p_size = needed };
                        return S_OK;
                    }
                    // SAFETY: `p_size` is checked non-null and readable/writable.
                    let cap = unsafe { *p_size };
                    // SAFETY: `p_size` is checked non-null.
                    unsafe { *p_size = needed };
                    if cap < needed {
                        return DXGI_ERROR_MORE_DATA;
                    }
                    unk.clone().into_raw()
                }
            }
        };
        // SAFETY: `data` is non-null with capacity `cap >= size_of::<usize>()`; unaligned write
        // handles arbitrary caller buffer alignment.
        unsafe { data.cast::<usize>().write_unaligned(raw_unk) };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_buffer(this: usize, buffer: u32, riid: *const Guid, out: *mut usize) -> i32 {
        if riid.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `out` is checked non-null and is a COM out-pointer.
        unsafe { *out = 0 };
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let res: Option<ComPtr<IUnknown>> = {
            let mut inner = crate::sys::lock(&com.inner);
            let cur_slot = inner.current_slot;
            let buf_count = inner.desc.buffer_count;
            match &mut inner.backend {
                Backend::D3d12 { ring, .. } => {
                    if buffer >= buf_count || (buffer as usize) >= SLOTS {
                        return DXGI_ERROR_INVALID_CALL;
                    }
                    ring.as_ref()
                        .and_then(|r| r.textures.get(buffer as usize).and_then(Option::as_ref))
                        .map(ComPtrExt::as_unknown)
                }
                Backend::D3d11 {
                    ring,
                    last_returned_slot,
                    has_returned_buffer,
                    get_buffer_called_since_present,
                    cached_rtv,
                    ..
                } => {
                    // In D3D11, only buffer 0 is accessible and it always refers to
                    // the current back buffer (or the internal MSAA backbuffer when sample_count > 1).
                    let target_slot =
                        d3d11_get_buffer_slot(cur_slot, *last_returned_slot, *cached_rtv);
                    if buffer != 0 || target_slot >= SLOTS {
                        return DXGI_ERROR_INVALID_CALL;
                    }
                    let tex = ring.as_ref().and_then(|r| {
                        r.msaa_backbuffer
                            .as_ref()
                            .or_else(|| r.textures.get(target_slot).and_then(Option::as_ref))
                    });
                    if tex.is_some() {
                        *last_returned_slot = target_slot;
                        *has_returned_buffer = true;
                        *get_buffer_called_since_present = true;
                    }
                    tex.map(ComPtrExt::as_unknown)
                }
            }
        };
        let Some(res) = res else {
            return DXGI_ERROR_INVALID_CALL;
        };
        // SAFETY: `riid` is checked non-null and points to a `Guid`.
        let iid = unsafe { *riid };
        res.query_raw(&iid, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_fullscreen_state(this: usize, fullscreen: i32, _target: usize) -> i32 {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let on = fullscreen != 0;
        {
            let mut inner = crate::sys::lock(&com.inner);
            inner.want_fullscreen = on;
        }
        crate::video::fullscreen::note_virtual_fullscreen(this, on);
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_fullscreen_state(this: usize, fullscreen: *mut i32, target: *mut usize) -> i32 {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let (want_fs, factory) = {
            let inner = crate::sys::lock(&com.inner);
            let fac = if inner.want_fullscreen && !target.is_null() {
                inner.factory.clone()
            } else {
                None
            };
            (inner.want_fullscreen, fac)
        };
        if !fullscreen.is_null() {
            // SAFETY: `fullscreen` is checked non-null.
            unsafe { *fullscreen = i32::from(want_fs) };
        }
        if !target.is_null() {
            let out = if want_fs {
                find_containing_output(factory.as_ref()).map_or(0, ComPtr::into_raw)
            } else {
                0
            };
            // SAFETY: `target` is checked non-null.
            unsafe { *target = out };
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_desc(this: usize, out: *mut SwapChainDesc) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let inner = crate::sys::lock(&com.inner);
        // SAFETY: `out` is checked non-null and writable for one `SwapChainDesc`.
        unsafe {
            *out = SwapChainDesc {
                width: inner.desc.width,
                height: inner.desc.height,
                refresh_num: inner.fs_desc.refresh_num,
                refresh_den: inner.fs_desc.refresh_den,
                format: inner.desc.format,
                scanline: inner.fs_desc.scanline,
                scaling: inner.fs_desc.scaling,
                sample_count: inner.desc.sample_count,
                sample_quality: inner.desc.sample_quality,
                usage: inner.desc.buffer_usage,
                buffer_count: inner.desc.buffer_count,
                window: inner.hwnd,
                windowed: i32::from(!inner.want_fullscreen),
                effect: inner.desc.swap_effect,
                flags: inner.desc.flags,
            };
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_containing_output(this: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `out` is checked non-null and is a COM out-pointer.
        unsafe { *out = 0 };
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let factory = crate::sys::lock(&com.inner).factory.clone();
        let Some(output) = find_containing_output(factory.as_ref()) else {
            return DXGI_ERROR_NOT_FOUND;
        };
        // SAFETY: `out` is checked non-null and receives an owning COM pointer.
        unsafe { *out = output.into_raw() };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_frame_statistics(this: usize, stats: *mut FrameStatistics) -> i32 {
        if stats.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let count = crate::sys::lock(&com.inner).present_count;
        // SAFETY: `stats` is checked non-null and writable for one `FrameStatistics`.
        unsafe {
            *stats = FrameStatistics {
                present_count: count,
                present_refresh_count: count,
                sync_refresh_count: count,
                sync_qpc_time: 0,
                sync_gpu_time: 0,
            };
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_fullscreen_desc(this: usize, out: *mut FullscreenDesc) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let inner = crate::sys::lock(&com.inner);
        let mut fs = inner.fs_desc;
        fs.windowed = i32::from(!inner.want_fullscreen);
        // SAFETY: `out` is checked non-null and writable for one `FullscreenDesc`.
        unsafe { *out = fs };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_source_size(this: usize, width: u32, height: u32) -> i32 {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let mut inner = crate::sys::lock(&com.inner);
        if width == 0 || height == 0 || width > inner.desc.width || height > inner.desc.height {
            return E_INVALIDARG;
        }
        inner.source_size = (width, height);
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_source_size(this: usize, width: *mut u32, height: *mut u32) -> i32 {
        if width.is_null() || height.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let (w, h) = crate::sys::lock(&com.inner).source_size;
        // SAFETY: `width` and `height` are both checked non-null.
        unsafe {
            *width = w;
            *height = h;
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_maximum_frame_latency(this: usize, max_latency: u32) -> i32 {
        if max_latency == 0 || max_latency > 16 {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let mut inner = crate::sys::lock(&com.inner);
        let prev = inner.max_frame_latency;
        inner.max_frame_latency = max_latency;
        if !inner.waitable_sem.is_null() && max_latency > prev {
            // Match Windows DXGI: raising max latency immediately releases the delta, while
            // lowering it never drains the waitable semaphore (draining steals credits already
            // accounted for by callers that waited before lowering latency, deadlocking them).
            // SAFETY: `inner.waitable_sem` is a valid Win32 semaphore handle owned by `inner`.
            unsafe {
                ReleaseSemaphore(
                    inner.waitable_sem,
                    (max_latency - prev) as i32,
                    std::ptr::null_mut(),
                );
            }
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_frame_latency_waitable_object(this: usize) -> HANDLE {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return std::ptr::null_mut();
        };
        let sem = crate::sys::lock(&com.inner).waitable_sem;
        if sem.is_null() {
            return std::ptr::null_mut();
        }
        let mut dup: HANDLE = std::ptr::null_mut();
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle requiring no cleanup.
        let proc = unsafe { GetCurrentProcess() };
        // SAFETY: `sem` is a live semaphore handle owned by `inner` and `&mut dup` is valid.
        let ok = unsafe { DuplicateHandle(proc, sem, proc, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok != 0 { dup } else { std::ptr::null_mut() }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_current_back_buffer_index(this: usize) -> u32 {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return 0;
        };
        let inner = crate::sys::lock(&com.inner);
        if !inner.backend.is_d3d12() && is_bitblt_swap_effect(inner.desc.swap_effect) {
            0
        } else {
            let count = (inner.desc.buffer_count as usize).max(1);
            (inner.current_slot % count) as u32
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_check_color_space_support(this: usize, color_space: u32, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let format = crate::sys::lock(&com.inner).desc.format;
        let flags = if supports_color_space(format, color_space) {
            DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT
        } else {
            0
        };
        // SAFETY: `out` is checked non-null.
        unsafe { *out = flags };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_color_space1(this: usize, color_space: u32) -> i32 {
        // SAFETY: `this` is the COM `this` pointer from the vtable entry.
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let mut inner = crate::sys::lock(&com.inner);
        if !supports_color_space(inner.desc.format, color_space) {
            return E_INVALIDARG;
        }
        if inner.color_space != color_space {
            inner.color_space = color_space;
            log!("video: virtual DXGI swapchain colour space set to {color_space}");
            if inner.backend.bump_generation() {
                // Bump generation so the compositor re-opens the existing handles with the new colour space.
                inner.reported_epoch = 0;
                inner.ensure_reported();
            }
        }
        S_OK
    }
}

vsc_shims! {
    query_inner fn vsc_get_parent -> factory;
    query_inner fn vsc_get_device -> device;

    fn vsc_present(this: usize, sync_interval: u32, flags: u32) -> i32 => present_impl(this, sync_interval, flags);
    fn vsc_present1(this: usize, sync_interval: u32, flags: u32, _params: usize) -> i32 => present_impl(this, sync_interval, flags);
    fn vsc_resize_buffers(
        this: usize,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
    ) -> i32 => resize_impl(this, buffer_count, width, height, new_format, flags, std::ptr::null());
    fn vsc_resize_buffers1(
        this: usize,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
        _node_mask: *const u32,
        queues: *const usize,
    ) -> i32 => resize_impl(this, buffer_count, width, height, new_format, flags, queues);

    fn vsc_resize_target(_this: usize, _mode: *const ModeDesc) -> i32 => S_OK;
    fn vsc_is_temporary_mono_supported(_this: usize) -> i32 => 0;
    fn vsc_set_hdr_meta_data(_this: usize, _meta_type: u32, _size: u32, _meta: *const c_void) -> i32 => S_OK;

    null_out fn vsc_get_core_window(_this: usize, _riid: *const Guid; out: *mut usize) -> i32 => DXGI_ERROR_INVALID_CALL;
    null_out fn vsc_get_restrict_to_output(_this: usize; out: *mut usize) -> i32 => DXGI_ERROR_NOT_FOUND;

    get fn vsc_get_last_present_count -> present_count : u32;
    get fn vsc_get_desc1 -> desc : SwapChainDesc1;
    get fn vsc_get_hwnd -> hwnd : usize;
    get fn vsc_get_background_color -> background_color : [f32; 4];
    get fn vsc_get_rotation -> rotation : u32;
    get fn vsc_get_maximum_frame_latency -> max_frame_latency : u32;
    get fn vsc_get_matrix_transform -> matrix : [f32; 6];

    set_ptr fn vsc_set_background_color -> background_color : [f32; 4];
    set_ptr fn vsc_set_matrix_transform -> matrix : [f32; 6];
    set_val fn vsc_set_rotation -> rotation : u32;
}
