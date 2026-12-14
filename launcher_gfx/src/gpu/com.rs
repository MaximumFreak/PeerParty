//! Extra D3D11, DXGI, and DirectComposition COM interfaces and extension methods
//! needed by `launcher_gfx::gpu`, built on [`peerparty_base::com`].

use peerparty_base::com::d3d11::{
    AdapterDesc, ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4,
    ID3D11Fence, ID3D11ShaderResourceView, ID3D11Texture2D, IDXGIAdapter, IDXGIFactory1,
};
use peerparty_base::com::{ComIid, ComInterface, ComPtr, Guid};
use windows_sys::Win32::Foundation::{HANDLE, HWND};

use super::display::{Luid, OutputDesc1};

const IID_IDXGIADAPTER: Guid = Guid(
    0x2411e7e1,
    0x12ac,
    0x4ccf,
    [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
);
const IID_ID3D11TEXTURE2D: Guid = Guid(
    0x6f15aaf2,
    0xd208,
    0x4e89,
    [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
);

#[inline]
unsafe fn vtable_slot<T: ComInterface>(obj: &ComPtr<T>, slot: usize) -> usize {
    let raw = obj.as_raw() as *const *const usize;
    unsafe { *(*raw).add(slot) }
}

/// `DXGI_ADAPTER_DESC1` (`DXGI_ADAPTER_DESC` + `Flags`).
#[repr(C)]
struct AdapterDesc1 {
    base: AdapterDesc,
    _flags: u32,
}

// --- Local COM interface marker types ---

pub(super) struct IDXGIFactory2;
pub(super) struct IDXGIFactory4;
pub(super) struct IDXGIFactory5;
pub(super) struct IDXGIAdapter1;
pub(super) struct IDXGIOutput;
pub(super) struct IDXGIOutput6;
pub(super) struct IDXGISwapChain1;
pub(super) struct IDXGISwapChain2;
pub(super) struct IDXGISwapChain3;
pub(super) struct IDXGIDevice;
pub(super) struct ID3D11Device1;
pub(super) struct IDCompositionDevice;
pub(super) struct IDCompositionTarget;
pub(super) struct IDCompositionVisual;

unsafe impl ComInterface for IDXGIFactory2 {}
unsafe impl ComInterface for IDXGIFactory4 {}
unsafe impl ComInterface for IDXGIFactory5 {}
unsafe impl ComInterface for IDXGIAdapter1 {}
unsafe impl ComInterface for IDXGIOutput {}
unsafe impl ComInterface for IDXGIOutput6 {}
unsafe impl ComInterface for IDXGISwapChain1 {}
unsafe impl ComInterface for IDXGISwapChain2 {}
unsafe impl ComInterface for IDXGISwapChain3 {}
unsafe impl ComInterface for IDXGIDevice {}
unsafe impl ComInterface for ID3D11Device1 {}
unsafe impl ComInterface for IDCompositionDevice {}
unsafe impl ComInterface for IDCompositionTarget {}
unsafe impl ComInterface for IDCompositionVisual {}

unsafe impl ComIid for IDXGIFactory2 {
    const IID: Guid = Guid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    );
}

unsafe impl ComIid for IDXGIFactory4 {
    const IID: Guid = Guid(
        0x1bc6ea02,
        0xef36,
        0x464f,
        [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
    );
}

unsafe impl ComIid for IDXGIFactory5 {
    const IID: Guid = Guid(
        0x7632e1f5,
        0xee65,
        0x4dca,
        [0x87, 0xfd, 0x84, 0xcd, 0x75, 0xf8, 0x83, 0x8d],
    );
}

unsafe impl ComIid for IDXGIOutput6 {
    const IID: Guid = Guid(
        0x068346e8,
        0xaaec,
        0x4b84,
        [0xad, 0xd7, 0x13, 0x7f, 0x51, 0x3f, 0x77, 0xa1],
    );
}

unsafe impl ComIid for IDXGISwapChain2 {
    const IID: Guid = Guid(
        0xa8be2ac4,
        0x199f,
        0x4946,
        [0xb3, 0x31, 0x79, 0x59, 0x9f, 0xb9, 0x8d, 0xe7],
    );
}

unsafe impl ComIid for IDXGISwapChain3 {
    const IID: Guid = Guid(
        0x94d99bdb,
        0xf1f8,
        0x4ab0,
        [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1],
    );
}

unsafe impl ComIid for IDXGIDevice {
    const IID: Guid = Guid(
        0x54ec77fa,
        0x1377,
        0x44e6,
        [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
    );
}

unsafe impl ComIid for ID3D11Device1 {
    const IID: Guid = Guid(
        0xa04bfb29,
        0x08ef,
        0x43d6,
        [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86],
    );
}

unsafe impl ComIid for IDCompositionDevice {
    const IID: Guid = Guid(
        0xc37ea93a,
        0xe7aa,
        0x450d,
        [0xb1, 0x6f, 0x97, 0x46, 0xcb, 0x04, 0x07, 0xf3],
    );
}

// --- Extension traits on local COM interfaces ---

pub(super) trait IDXGIFactory2Ext {
    /// `IDXGIFactory::MakeWindowAssociation` (slot 8).
    fn make_window_association(&self, hwnd: HWND, flags: u32) -> i32;
    /// `IDXGIFactory2::CreateSwapChainForHwnd` (slot 15).
    fn create_swap_chain_for_hwnd(
        &self,
        device: &ComPtr<ID3D11Device>,
        hwnd: HWND,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain1>, i32>;
    /// `IDXGIFactory2::GetSharedResourceAdapterLuid` (slot 17).
    fn get_shared_resource_adapter_luid(&self, handle: HANDLE) -> Option<Luid>;
    /// `IDXGIFactory2::CreateSwapChainForComposition` (slot 24).
    fn create_swap_chain_for_composition(
        &self,
        device: &ComPtr<ID3D11Device>,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain1>, i32>;
}

impl IDXGIFactory2Ext for ComPtr<IDXGIFactory2> {
    #[inline]
    fn make_window_association(&self, hwnd: HWND, flags: u32) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, HWND, u32) -> i32 =
                std::mem::transmute(vtable_slot(self, 8));
            f(self.as_raw(), hwnd, flags)
        }
    }

    #[inline]
    fn create_swap_chain_for_hwnd(
        &self,
        device: &ComPtr<ID3D11Device>,
        hwnd: HWND,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain1>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                usize,
                HWND,
                *const u32,
                usize,
                usize,
                *mut usize,
            ) -> i32 = std::mem::transmute(vtable_slot(self, 15));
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
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    #[inline]
    fn get_shared_resource_adapter_luid(&self, handle: HANDLE) -> Option<Luid> {
        let mut l = Luid { low: 0, high: 0 };
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *mut Luid) -> i32 =
                std::mem::transmute(vtable_slot(self, 17));
            f(self.as_raw(), handle, &mut l)
        };
        (hr >= 0).then_some(l)
    }

    #[inline]
    fn create_swap_chain_for_composition(
        &self,
        device: &ComPtr<ID3D11Device>,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain1>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const u32, usize, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 24));
            f(self.as_raw(), device.as_raw(), desc.as_ptr(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

pub(super) trait IDXGIFactory4Ext {
    /// `IDXGIFactory4::EnumAdapterByLuid` (slot 26).
    fn enum_adapter_by_luid(&self, luid: Luid) -> Option<ComPtr<IDXGIAdapter>>;
}

impl IDXGIFactory4Ext for ComPtr<IDXGIFactory4> {
    #[inline]
    fn enum_adapter_by_luid(&self, luid: Luid) -> Option<ComPtr<IDXGIAdapter>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, Luid, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 26));
            f(self.as_raw(), luid, &IID_IDXGIADAPTER, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }
}

pub(super) trait IDXGIFactory5Ext {
    /// `IDXGIFactory5::CheckFeatureSupport` (slot 28) for a `u32` feature flag.
    fn check_feature_support_u32(&self, feature: u32) -> Option<u32>;
}

impl IDXGIFactory5Ext for ComPtr<IDXGIFactory5> {
    #[inline]
    fn check_feature_support_u32(&self, feature: u32) -> Option<u32> {
        let mut val = 0u32;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut u32, u32) -> i32 =
                std::mem::transmute(vtable_slot(self, 28));
            f(self.as_raw(), feature, &mut val, 4)
        };
        (hr >= 0).then_some(val)
    }
}

pub(super) trait IDXGIAdapter1Ext {
    /// `IDXGIAdapter::EnumOutputs` (slot 7).
    fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>>;
    /// `IDXGIAdapter1::GetDesc1` (slot 10), returning the adapter's LUID.
    fn desc1_luid(&self) -> Option<Luid>;
}

impl IDXGIAdapter1Ext for ComPtr<IDXGIAdapter1> {
    #[inline]
    fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 7));
            f(self.as_raw(), index, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    #[inline]
    fn desc1_luid(&self) -> Option<Luid> {
        let mut d: AdapterDesc1 = unsafe { std::mem::zeroed() };
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut AdapterDesc1) -> i32 =
                std::mem::transmute(vtable_slot(self, 10));
            f(self.as_raw(), &mut d)
        };
        (hr >= 0).then_some(Luid {
            low: d.base.luid_low,
            high: d.base.luid_high,
        })
    }
}

pub(super) trait IDXGIOutput6Ext {
    /// `IDXGIOutput6::GetDesc1` (slot 27).
    fn desc1(&self) -> Result<OutputDesc1, i32>;
}

impl IDXGIOutput6Ext for ComPtr<IDXGIOutput6> {
    #[inline]
    fn desc1(&self) -> Result<OutputDesc1, i32> {
        let mut d: OutputDesc1 = unsafe { std::mem::zeroed() };
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut OutputDesc1) -> i32 =
                std::mem::transmute(vtable_slot(self, 27));
            f(self.as_raw(), &mut d)
        };
        if hr < 0 {
            return Err(hr);
        }
        Ok(d)
    }
}

pub(super) trait IDXGISwapChain1Ext {
    /// `IDXGISwapChain::Present` (slot 8).
    fn present(&self, sync_interval: u32, flags: u32) -> i32;
    /// `IDXGISwapChain::GetBuffer` (slot 9) for `ID3D11Texture2D`.
    fn get_buffer(&self, buffer: u32) -> Result<ComPtr<ID3D11Texture2D>, i32>;
    /// `IDXGISwapChain::ResizeBuffers` (slot 13).
    fn resize_buffers(
        &self,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        swap_chain_flags: u32,
    ) -> i32;
}

impl IDXGISwapChain1Ext for ComPtr<IDXGISwapChain1> {
    #[inline]
    fn present(&self, sync_interval: u32, flags: u32) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32) -> i32 =
                std::mem::transmute(vtable_slot(self, 8));
            f(self.as_raw(), sync_interval, flags)
        }
    }

    #[inline]
    fn get_buffer(&self, buffer: u32) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 9));
            f(self.as_raw(), buffer, &IID_ID3D11TEXTURE2D, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    #[inline]
    fn resize_buffers(
        &self,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        swap_chain_flags: u32,
    ) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, u32, u32, u32) -> i32 =
                std::mem::transmute(vtable_slot(self, 13));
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

pub(super) trait IDXGISwapChain2Ext {
    /// `IDXGISwapChain2::SetMaximumFrameLatency` (slot 31).
    fn set_maximum_frame_latency(&self, max_latency: u32) -> i32;
    /// `IDXGISwapChain2::GetFrameLatencyWaitableObject` (slot 33).
    fn frame_latency_waitable_object(&self) -> HANDLE;
}

impl IDXGISwapChain2Ext for ComPtr<IDXGISwapChain2> {
    #[inline]
    fn set_maximum_frame_latency(&self, max_latency: u32) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32) -> i32 =
                std::mem::transmute(vtable_slot(self, 31));
            f(self.as_raw(), max_latency)
        }
    }

    #[inline]
    fn frame_latency_waitable_object(&self) -> HANDLE {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> HANDLE =
                std::mem::transmute(vtable_slot(self, 33));
            f(self.as_raw())
        }
    }
}

pub(super) trait IDXGISwapChain3Ext {
    /// `IDXGISwapChain3::SetColorSpace1` (slot 38).
    fn set_color_space1(&self, space: u32) -> i32;
}

impl IDXGISwapChain3Ext for ComPtr<IDXGISwapChain3> {
    #[inline]
    fn set_color_space1(&self, space: u32) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32) -> i32 =
                std::mem::transmute(vtable_slot(self, 38));
            f(self.as_raw(), space)
        }
    }
}

pub(super) trait ID3D11Device1Ext {
    /// `ID3D11Device1::OpenSharedResource1` (slot 48) for `ID3D11Texture2D`.
    fn open_shared_resource1(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Texture2D>, i32>;
}

impl ID3D11Device1Ext for ComPtr<ID3D11Device1> {
    #[inline]
    fn open_shared_resource1(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 48));
            f(self.as_raw(), handle, &IID_ID3D11TEXTURE2D, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

pub(super) trait IDCompositionDeviceExt {
    /// `IDCompositionDevice::Commit` (slot 3).
    fn commit(&self) -> i32;
    /// `IDCompositionDevice::WaitForCommitCompletion` (slot 4).
    fn wait_for_commit_completion(&self) -> i32;
    /// `IDCompositionDevice::CreateTargetForHwnd` (slot 6).
    fn create_target_for_hwnd(
        &self,
        hwnd: HWND,
        topmost: bool,
    ) -> Result<ComPtr<IDCompositionTarget>, i32>;
    /// `IDCompositionDevice::CreateVisual` (slot 7).
    fn create_visual(&self) -> Result<ComPtr<IDCompositionVisual>, i32>;
}

impl IDCompositionDeviceExt for ComPtr<IDCompositionDevice> {
    #[inline]
    fn commit(&self) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 3));
            f(self.as_raw())
        }
    }

    #[inline]
    fn wait_for_commit_completion(&self) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 4));
            f(self.as_raw())
        }
    }

    #[inline]
    fn create_target_for_hwnd(
        &self,
        hwnd: HWND,
        topmost: bool,
    ) -> Result<ComPtr<IDCompositionTarget>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HWND, i32, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 6));
            f(self.as_raw(), hwnd, i32::from(topmost), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    #[inline]
    fn create_visual(&self) -> Result<ComPtr<IDCompositionVisual>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 7));
            f(self.as_raw(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

pub(super) trait IDCompositionTargetExt {
    /// `IDCompositionTarget::SetRoot` (slot 3).
    fn set_root(&self, visual: Option<&ComPtr<IDCompositionVisual>>) -> i32;
}

impl IDCompositionTargetExt for ComPtr<IDCompositionTarget> {
    #[inline]
    fn set_root(&self, visual: Option<&ComPtr<IDCompositionVisual>>) -> i32 {
        let raw = visual.map_or(0, ComPtr::as_raw);
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 3));
            f(self.as_raw(), raw)
        }
    }
}

pub(super) trait IDCompositionVisualExt {
    /// `IDCompositionVisual::SetContent` (slot 15).
    fn set_content(&self, content: Option<&ComPtr<IDXGISwapChain1>>) -> i32;
}

impl IDCompositionVisualExt for ComPtr<IDCompositionVisual> {
    #[inline]
    fn set_content(&self, content: Option<&ComPtr<IDXGISwapChain1>>) -> i32 {
        let raw = content.map_or(0, ComPtr::as_raw);
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 15));
            f(self.as_raw(), raw)
        }
    }
}

// --- Extension traits on `peerparty_base::com::d3d11` interfaces ---

pub(super) trait IDXGIFactory1Ext {
    /// `IDXGIFactory1::EnumAdapters1` (slot 12).
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>>;
}

impl IDXGIFactory1Ext for ComPtr<IDXGIFactory1> {
    #[inline]
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 12));
            f(self.as_raw(), index, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }
}

pub(super) trait ID3D11DeviceExt {
    /// `ID3D11Device::CreateShaderResourceView` (slot 7) with an explicit descriptor.
    fn create_shader_resource_view_with_desc(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
        desc: &[u32; 6],
    ) -> Result<ComPtr<ID3D11ShaderResourceView>, i32>;
}

impl ID3D11DeviceExt for ComPtr<ID3D11Device> {
    #[inline]
    fn create_shader_resource_view_with_desc(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
        desc: &[u32; 6],
    ) -> Result<ComPtr<ID3D11ShaderResourceView>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 7));
            f(self.as_raw(), resource.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

pub(super) trait ID3D11Device5Ext {
    /// `ID3D11Device5::OpenSharedFence` (slot 67).
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32>;
}

impl ID3D11Device5Ext for ComPtr<ID3D11Device5> {
    #[inline]
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 67));
            f(self.as_raw(), handle, &ID3D11Fence::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

pub(super) trait ID3D11FenceExt {
    /// `ID3D11Fence::SetEventOnCompletion` (slot 9).
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32;
}

impl ID3D11FenceExt for ComPtr<ID3D11Fence> {
    #[inline]
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u64, HANDLE) -> i32 =
                std::mem::transmute(vtable_slot(self, 9));
            f(self.as_raw(), value, event)
        }
    }
}

pub(super) trait ID3D11DeviceContextExt {
    /// `ID3D11DeviceContext::Draw` (slot 13).
    fn draw(&self, vertex_count: u32, start_vertex_location: u32);
    /// `ID3D11DeviceContext::IASetInputLayout(NULL)` (slot 17).
    fn ia_clear_input_layout(&self);
    /// `ID3D11DeviceContext::GSSetShader(NULL, NULL, 0)` (slot 23).
    fn gs_clear_shader(&self);
    /// `ID3D11DeviceContext::HSSetShader(NULL, NULL, 0)` (slot 60).
    fn hs_clear_shader(&self);
    /// `ID3D11DeviceContext::DSSetShader(NULL, NULL, 0)` (slot 64).
    fn ds_clear_shader(&self);
    /// `ID3D11DeviceContext::ClearState` (slot 110).
    fn clear_state(&self);
}

impl ID3D11DeviceContextExt for ComPtr<ID3D11DeviceContext> {
    #[inline]
    fn draw(&self, vertex_count: u32, start_vertex_location: u32) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32) -> () =
                std::mem::transmute(vtable_slot(self, 13));
            f(self.as_raw(), vertex_count, start_vertex_location);
        }
    }

    #[inline]
    fn ia_clear_input_layout(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> () =
                std::mem::transmute(vtable_slot(self, 17));
            f(self.as_raw(), 0);
        }
    }

    #[inline]
    fn gs_clear_shader(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(vtable_slot(self, 23));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    #[inline]
    fn hs_clear_shader(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(vtable_slot(self, 60));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    #[inline]
    fn ds_clear_shader(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(vtable_slot(self, 64));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    #[inline]
    fn clear_state(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> () =
                std::mem::transmute(vtable_slot(self, 110));
            f(self.as_raw());
        }
    }
}

pub(super) trait ID3D11DeviceContext4Ext {
    /// `ID3D11DeviceContext4::Wait` (slot 148).
    fn wait(&self, fence: &ComPtr<ID3D11Fence>, value: u64) -> i32;
}

impl ID3D11DeviceContext4Ext for ComPtr<ID3D11DeviceContext4> {
    #[inline]
    fn wait(&self, fence: &ComPtr<ID3D11Fence>, value: u64) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u64) -> i32 =
                std::mem::transmute(vtable_slot(self, 148));
            f(self.as_raw(), fence.as_raw(), value)
        }
    }
}
