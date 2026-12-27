//! Typed DXGI COM interface wrappers built on [`crate::com::ComPtr`].

use std::ffi::c_void;

use windows_sys::Win32::Foundation::{HANDLE, HWND};

use super::d3d11::{ID3D11Device, ID3D11Texture2D};
use super::{ComIid, ComInterface, ComPtr, Guid};

/// Win32 `LUID` (locally unique adapter identifier).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Luid {
    /// Low 32 bits (`LowPart`).
    pub low: u32,
    /// High 32 bits (`HighPart`).
    pub high: i32,
}

/// `DXGI_ADAPTER_DESC`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AdapterDesc {
    /// UTF-16 adapter description string.
    pub description: [u16; 128],
    /// PCI vendor ID.
    pub vendor: u32,
    /// PCI device ID.
    pub device: u32,
    /// PCI subsystem ID.
    pub subsys: u32,
    /// PCI revision number.
    pub revision: u32,
    /// Dedicated video memory in bytes.
    pub video_memory: usize,
    /// Dedicated system memory in bytes.
    pub system_memory: usize,
    /// Shared system memory in bytes.
    pub shared_memory: usize,
    /// Low 32 bits of the adapter `LUID`.
    pub luid_low: u32,
    /// High 32 bits of the adapter `LUID`.
    pub luid_high: i32,
}

/// `DXGI_ADAPTER_DESC1` (`DXGI_ADAPTER_DESC` + `Flags`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AdapterDesc1 {
    /// Base `DXGI_ADAPTER_DESC` fields.
    pub base: AdapterDesc,
    /// `DXGI_ADAPTER_FLAG` bitmask.
    pub flags: u32,
}

/// `DXGI_OUTPUT_DESC1`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OutputDesc1 {
    /// UTF-16 output device name.
    pub device_name: [u16; 32],
    /// Desktop coordinates `(left, top, right, bottom)`.
    pub desktop: [i32; 4],
    /// Non-zero when the output is attached to the desktop.
    pub attached: i32,
    /// `DXGI_MODE_ROTATION` value.
    pub rotation: u32,
    /// Win32 `HMONITOR` handle stored as `usize`.
    pub monitor: usize,
    /// Bits per color channel.
    pub bits_per_color: u32,
    /// `DXGI_COLOR_SPACE_TYPE` value.
    pub color_space: u32,
    /// Display color primaries `(Rx, Ry, Gx, Gy, Bx, By, Wx, Wy)`.
    pub primaries: [f32; 8],
    /// Minimum luminance in nits.
    pub min_luminance: f32,
    /// Maximum luminance in nits.
    pub max_luminance: f32,
    /// Maximum full-frame luminance in nits.
    pub max_full_frame_luminance: f32,
}

// --- Interface marker types ---

/// `IDXGIResource1` COM interface marker.
pub struct IDXGIResource1;
/// `IDXGIFactory1` COM interface marker.
pub struct IDXGIFactory1;
/// `IDXGIFactory2` COM interface marker.
pub struct IDXGIFactory2;
/// `IDXGIFactory4` COM interface marker.
pub struct IDXGIFactory4;
/// `IDXGIFactory5` COM interface marker.
pub struct IDXGIFactory5;
/// `IDXGIAdapter` COM interface marker.
pub struct IDXGIAdapter;
/// `IDXGIAdapter1` COM interface marker.
pub struct IDXGIAdapter1;
/// `IDXGIOutput` COM interface marker.
pub struct IDXGIOutput;
/// `IDXGIOutput6` COM interface marker.
pub struct IDXGIOutput6;
/// `IDXGISwapChain1` COM interface marker.
pub struct IDXGISwapChain1;
/// `IDXGISwapChain2` COM interface marker.
pub struct IDXGISwapChain2;
/// `IDXGISwapChain3` COM interface marker.
pub struct IDXGISwapChain3;
/// `IDXGIDevice` COM interface marker.
pub struct IDXGIDevice;

// SAFETY: `IDXGIResource1` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIResource1 {}
// SAFETY: `IDXGIFactory1` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIFactory1 {}
// SAFETY: `IDXGIFactory2` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIFactory2 {}
// SAFETY: `IDXGIFactory4` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIFactory4 {}
// SAFETY: `IDXGIFactory5` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIFactory5 {}
// SAFETY: `IDXGIAdapter` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIAdapter {}
// SAFETY: `IDXGIAdapter1` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIAdapter1 {}
// SAFETY: `IDXGIOutput` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIOutput {}
// SAFETY: `IDXGIOutput6` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIOutput6 {}
// SAFETY: `IDXGISwapChain1` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGISwapChain1 {}
// SAFETY: `IDXGISwapChain2` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGISwapChain2 {}
// SAFETY: `IDXGISwapChain3` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGISwapChain3 {}
// SAFETY: `IDXGIDevice` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDXGIDevice {}

// SAFETY: Matches the documented Windows COM IID for `IDXGIResource1`.
unsafe impl ComIid for IDXGIResource1 {
    const IID: Guid = Guid(
        0x30961379,
        0x4609,
        0x4a41,
        [0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGIFactory1`.
unsafe impl ComIid for IDXGIFactory1 {
    const IID: Guid = Guid(
        0x770aae78,
        0xf26f,
        0x4dba,
        [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGIFactory2`.
unsafe impl ComIid for IDXGIFactory2 {
    const IID: Guid = Guid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGIFactory4`.
unsafe impl ComIid for IDXGIFactory4 {
    const IID: Guid = Guid(
        0x1bc6ea02,
        0xef36,
        0x464f,
        [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGIFactory5`.
unsafe impl ComIid for IDXGIFactory5 {
    const IID: Guid = Guid(
        0x7632e1f5,
        0xee65,
        0x4dca,
        [0x87, 0xfd, 0x84, 0xcd, 0x75, 0xf8, 0x83, 0x8d],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGIAdapter`.
unsafe impl ComIid for IDXGIAdapter {
    const IID: Guid = Guid(
        0x2411e7e1,
        0x12ac,
        0x4ccf,
        [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGIOutput6`.
unsafe impl ComIid for IDXGIOutput6 {
    const IID: Guid = Guid(
        0x068346e8,
        0xaaec,
        0x4b84,
        [0xad, 0xd7, 0x13, 0x7f, 0x51, 0x3f, 0x77, 0xa1],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGISwapChain2`.
unsafe impl ComIid for IDXGISwapChain2 {
    const IID: Guid = Guid(
        0xa8be2ac4,
        0x199f,
        0x4946,
        [0xb3, 0x31, 0x79, 0x59, 0x9f, 0xb9, 0x8d, 0xe7],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGISwapChain3`.
unsafe impl ComIid for IDXGISwapChain3 {
    const IID: Guid = Guid(
        0x94d99bdb,
        0xf1f8,
        0x4ab0,
        [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1],
    );
}

// SAFETY: Matches the documented Windows COM IID for `IDXGIDevice`.
unsafe impl ComIid for IDXGIDevice {
    const IID: Guid = Guid(
        0x54ec77fa,
        0x1377,
        0x44e6,
        [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
    );
}

const E_POINTER: i32 = 0x8000_4003_u32 as i32;

// --- IDXGIResource1 ---

impl ComPtr<IDXGIResource1> {
    /// `IDXGIResource1::CreateSharedHandle` (slot 13).
    #[inline]
    pub fn create_shared_handle(&self, access: u32) -> Result<*mut c_void, i32> {
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: `self.ptr` is a valid `IDXGIResource1` whose vtable slot 13 is `CreateSharedHandle`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32, usize, *mut *mut c_void) -> i32 =
                std::mem::transmute(self.vtable_slot(13));
            f(self.as_raw(), 0, access, 0, &mut handle)
        };
        if hr < 0 {
            return Err(hr);
        }
        if handle.is_null() {
            return Err(E_POINTER);
        }
        Ok(handle)
    }
}

// --- IDXGIFactory1 ---

impl ComPtr<IDXGIFactory1> {
    /// `IDXGIFactory::EnumAdapters` (slot 7).
    #[inline]
    pub fn enum_adapters(&self, index: u32) -> Option<ComPtr<IDXGIAdapter>> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDXGIFactory` whose vtable slot 7 is `EnumAdapters`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), index, &mut out)
        };
        if hr < 0 {
            return None;
        }
        // SAFETY: On success, `IDXGIFactory::EnumAdapters` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }
    }
}

/// Extension methods on [`ComPtr<IDXGIFactory1>`] kept as an opt-in trait so crates with
/// their own `IDXGIAdapter1` wrappers are not shadowed.
pub trait IDXGIFactory1Ext {
    /// `IDXGIFactory1::EnumAdapters1` (slot 12).
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>>;
}

impl IDXGIFactory1Ext for ComPtr<IDXGIFactory1> {
    #[inline]
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDXGIFactory1` whose vtable slot 12 is `EnumAdapters1`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(12));
            f(self.as_raw(), index, &mut out)
        };
        if hr < 0 {
            return None;
        }
        // SAFETY: On success, `IDXGIFactory1::EnumAdapters1` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }
    }
}

// --- IDXGIFactory2 / 4 / 5 ---

impl ComPtr<IDXGIFactory2> {
    /// `IDXGIFactory::MakeWindowAssociation` (slot 8).
    #[inline]
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque Win32 handle, not a dereferenced pointer"
    )]
    pub fn make_window_association(&self, hwnd: HWND, flags: u32) -> i32 {
        // SAFETY: `self.ptr` is a valid `IDXGIFactory` whose vtable slot 8 is `MakeWindowAssociation`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, HWND, u32) -> i32 =
                std::mem::transmute(self.vtable_slot(8));
            f(self.as_raw(), hwnd, flags)
        }
    }

    /// `IDXGIFactory2::CreateSwapChainForHwnd` (slot 15).
    #[inline]
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque Win32 handle, not a dereferenced pointer"
    )]
    pub fn create_swap_chain_for_hwnd(
        &self,
        device: &ComPtr<ID3D11Device>,
        hwnd: HWND,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain1>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDXGIFactory2` whose vtable slot 15 is `CreateSwapChainForHwnd`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                usize,
                HWND,
                *const u32,
                usize,
                usize,
                *mut usize,
            ) -> i32 = std::mem::transmute(self.vtable_slot(15));
            f(
                self.as_raw(),
                device.as_raw(),
                hwnd,
                desc.as_ptr(),
                0,
                0,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `IDXGIFactory2::CreateSwapChainForHwnd` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(E_POINTER)
    }

    /// `IDXGIFactory2::GetSharedResourceAdapterLuid` (slot 17).
    #[inline]
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HANDLE is an opaque Win32 handle, not a dereferenced pointer"
    )]
    pub fn get_shared_resource_adapter_luid(&self, handle: HANDLE) -> Option<Luid> {
        let mut l = Luid { low: 0, high: 0 };
        // SAFETY: `self.ptr` is a valid `IDXGIFactory2` whose vtable slot 17 is `GetSharedResourceAdapterLuid`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *mut Luid) -> i32 =
                std::mem::transmute(self.vtable_slot(17));
            f(self.as_raw(), handle, &mut l)
        };
        (hr >= 0).then_some(l)
    }

    /// `IDXGIFactory2::CreateSwapChainForComposition` (slot 24).
    #[inline]
    pub fn create_swap_chain_for_composition(
        &self,
        device: &ComPtr<ID3D11Device>,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain1>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDXGIFactory2` whose vtable slot 24 is `CreateSwapChainForComposition`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const u32, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(24));
            f(self.as_raw(), device.as_raw(), desc.as_ptr(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `IDXGIFactory2::CreateSwapChainForComposition` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(E_POINTER)
    }
}

impl ComPtr<IDXGIFactory4> {
    /// `IDXGIFactory4::EnumAdapterByLuid` (slot 26).
    #[inline]
    pub fn enum_adapter_by_luid(&self, luid: Luid) -> Option<ComPtr<IDXGIAdapter>> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDXGIFactory4` whose vtable slot 26 is `EnumAdapterByLuid`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, Luid, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(26));
            f(self.as_raw(), luid, &IDXGIAdapter::IID, &mut out)
        };
        if hr < 0 {
            return None;
        }
        // SAFETY: On success, `IDXGIFactory4::EnumAdapterByLuid` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }
    }
}

impl ComPtr<IDXGIFactory5> {
    /// `IDXGIFactory5::CheckFeatureSupport` (slot 28) for a `u32` feature flag.
    #[inline]
    pub fn check_feature_support_u32(&self, feature: u32) -> Option<u32> {
        let mut val = 0u32;
        // SAFETY: `self.ptr` is a valid `IDXGIFactory5` whose vtable slot 28 is `CheckFeatureSupport`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut u32, u32) -> i32 =
                std::mem::transmute(self.vtable_slot(28));
            f(self.as_raw(), feature, &mut val, 4)
        };
        (hr >= 0).then_some(val)
    }
}

// --- IDXGIAdapter / IDXGIAdapter1 ---

impl ComPtr<IDXGIAdapter> {
    /// `IDXGIAdapter::GetDesc` (slot 8).
    #[inline]
    pub fn desc(&self) -> Result<AdapterDesc, i32> {
        // SAFETY: This `#[repr(C)]` Win32 descriptor struct is plain-old-data where zero bits are valid.
        let mut d: AdapterDesc = unsafe { std::mem::zeroed() };
        // SAFETY: `self.ptr` is a valid `IDXGIAdapter` whose vtable slot 8 is `GetDesc`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut AdapterDesc) -> i32 =
                std::mem::transmute(self.vtable_slot(8));
            f(self.as_raw(), &mut d)
        };
        if hr < 0 {
            return Err(hr);
        }
        Ok(d)
    }
}

impl ComPtr<IDXGIAdapter1> {
    /// `IDXGIAdapter::EnumOutputs` (slot 7).
    #[inline]
    pub fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDXGIAdapter` whose vtable slot 7 is `EnumOutputs`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), index, &mut out)
        };
        if hr < 0 {
            return None;
        }
        // SAFETY: On success, `IDXGIAdapter::EnumOutputs` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDXGIAdapter1::GetDesc1` (slot 10).
    #[inline]
    pub fn desc1(&self) -> Result<AdapterDesc1, i32> {
        // SAFETY: This `#[repr(C)]` Win32 descriptor struct is plain-old-data where zero bits are valid.
        let mut d: AdapterDesc1 = unsafe { std::mem::zeroed() };
        // SAFETY: `self.ptr` is a valid `IDXGIAdapter1` whose vtable slot 10 is `GetDesc1`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut AdapterDesc1) -> i32 =
                std::mem::transmute(self.vtable_slot(10));
            f(self.as_raw(), &mut d)
        };
        if hr < 0 {
            return Err(hr);
        }
        Ok(d)
    }

    /// `IDXGIAdapter1::GetDesc1` (slot 10), returning only the adapter's LUID.
    #[inline]
    pub fn desc1_luid(&self) -> Option<Luid> {
        let d = self.desc1().ok()?;
        Some(Luid {
            low: d.base.luid_low,
            high: d.base.luid_high,
        })
    }
}

// --- IDXGIOutput6 ---

impl ComPtr<IDXGIOutput6> {
    /// `IDXGIOutput6::GetDesc1` (slot 27).
    #[inline]
    pub fn desc1(&self) -> Result<OutputDesc1, i32> {
        // SAFETY: This `#[repr(C)]` Win32 descriptor struct is plain-old-data where zero bits are valid.
        let mut d: OutputDesc1 = unsafe { std::mem::zeroed() };
        // SAFETY: `self.ptr` is a valid `IDXGIOutput6` whose vtable slot 27 is `GetDesc1`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut OutputDesc1) -> i32 =
                std::mem::transmute(self.vtable_slot(27));
            f(self.as_raw(), &mut d)
        };
        if hr < 0 {
            return Err(hr);
        }
        Ok(d)
    }
}

// --- IDXGISwapChain1 / 2 / 3 ---

impl ComPtr<IDXGISwapChain1> {
    /// `IDXGISwapChain::Present` (slot 8).
    #[inline]
    pub fn present(&self, sync_interval: u32, flags: u32) -> i32 {
        // SAFETY: `self.ptr` is a valid `IDXGISwapChain` whose vtable slot 8 is `Present`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32) -> i32 =
                std::mem::transmute(self.vtable_slot(8));
            f(self.as_raw(), sync_interval, flags)
        }
    }

    /// `IDXGISwapChain::GetBuffer` (slot 9) for `ID3D11Texture2D`.
    #[inline]
    pub fn get_buffer(&self, buffer: u32) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDXGISwapChain` whose vtable slot 9 is `GetBuffer`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(9));
            f(self.as_raw(), buffer, &ID3D11Texture2D::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `IDXGISwapChain::GetBuffer` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(E_POINTER)
    }

    /// `IDXGISwapChain::ResizeBuffers` (slot 13).
    #[inline]
    pub fn resize_buffers(
        &self,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        swap_chain_flags: u32,
    ) -> i32 {
        // SAFETY: `self.ptr` is a valid `IDXGISwapChain` whose vtable slot 13 is `ResizeBuffers`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, u32, u32, u32) -> i32 =
                std::mem::transmute(self.vtable_slot(13));
            f(
                self.as_raw(),
                buffer_count,
                width,
                height,
                new_format,
                swap_chain_flags,
            )
        }
    }
}

impl ComPtr<IDXGISwapChain2> {
    /// `IDXGISwapChain2::SetMaximumFrameLatency` (slot 31).
    #[inline]
    pub fn set_maximum_frame_latency(&self, max_latency: u32) -> i32 {
        // SAFETY: `self.ptr` is a valid `IDXGISwapChain2` whose vtable slot 31 is `SetMaximumFrameLatency`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32) -> i32 =
                std::mem::transmute(self.vtable_slot(31));
            f(self.as_raw(), max_latency)
        }
    }

    /// `IDXGISwapChain2::GetFrameLatencyWaitableObject` (slot 33).
    #[inline]
    pub fn frame_latency_waitable_object(&self) -> HANDLE {
        // SAFETY: `self.ptr` is a valid `IDXGISwapChain2` whose vtable slot 33 is `GetFrameLatencyWaitableObject`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize) -> HANDLE =
                std::mem::transmute(self.vtable_slot(33));
            f(self.as_raw())
        }
    }
}

impl ComPtr<IDXGISwapChain3> {
    /// `IDXGISwapChain3::SetColorSpace1` (slot 38).
    #[inline]
    pub fn set_color_space1(&self, space: u32) -> i32 {
        // SAFETY: `self.ptr` is a valid `IDXGISwapChain3` whose vtable slot 38 is `SetColorSpace1`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32) -> i32 =
                std::mem::transmute(self.vtable_slot(38));
            f(self.as_raw(), space)
        }
    }
}
