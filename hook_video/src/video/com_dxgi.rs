use peerparty_base::com::d3d11::{ID3D11Device, ID3D11Texture2D, IDXGIFactory1};
#[cfg(test)]
use peerparty_base::com::d3d11::{ID3D11Device5, ID3D11Fence, IDXGIAdapter};
use peerparty_base::com::{ComIid, ComPtr, Guid as BaseGuid};

use super::{
    Guid, ID3D12Device, IDXGIAdapter1, IDXGIAdapter3, IDXGIFactory, IDXGIFactory2, IDXGIOutput,
    IDXGIOutput1, IDXGISwapChain, IDXGISwapChain1, IDXGISwapChain3, IID_ID3D11DEVICE,
    IID_ID3D11TEXTURE2D, IID_ID3D12DEVICE, SwapChainDesc, slot,
};
#[cfg(test)]
use super::{ID3D11Device1, ID3D12CommandQueue, IDXGIFactory4, IID_IDXGIADAPTER};

/// Declares an extension trait exposing vtable slot addresses on `ComPtr<I>`.
macro_rules! com_slot_ext {
    ($vis:vis trait $trait_name:ident for $iface:ty { $($fn_name:ident => $slot:expr),* $(,)? }) => {
        $vis trait $trait_name {
            $(fn $fn_name(&self) -> usize;)*
        }

        impl $trait_name for ComPtr<$iface> {
            $(
                #[inline]
                fn $fn_name(&self) -> usize {
                    $crate::video::com::slot(self.as_raw(), $slot)
                }
            )*
        }
    };
}
#[cfg(test)]
pub(super) use com_slot_ext;

/// Extension methods on `ComPtr<IDXGISwapChain>`.
pub(crate) trait DxgiSwapChainExt {
    fn parent<U: ComIid>(&self) -> Option<ComPtr<U>>;
    fn device_d3d11(&self) -> Option<ComPtr<ID3D11Device>>;
    fn device_d3d12(&self) -> Option<ComPtr<ID3D12Device>>;
    #[cfg(test)]
    fn present(&self, sync_interval: u32, flags: u32) -> i32;
    fn get_buffer_d3d11(&self, buffer: u32) -> Option<ComPtr<ID3D11Texture2D>>;
    fn desc(&self) -> Result<SwapChainDesc, i32>;
    fn containing_output(&self) -> Option<ComPtr<IDXGIOutput>>;
    fn present_slot(&self) -> usize;
    fn set_fullscreen_state_slot(&self) -> usize;
    fn get_fullscreen_state_slot(&self) -> usize;
    fn resize_buffers_slot(&self) -> usize;
    fn resize_target_slot(&self) -> usize;
}

impl DxgiSwapChainExt for ComPtr<IDXGISwapChain> {
    /// `IDXGIObject::GetParent` (slot 6).
    #[inline]
    fn parent<U: ComIid>(&self) -> Option<ComPtr<U>> {
        com_call_ptr_opt!(self.as_raw(), 6, (&U::IID => *const BaseGuid))
    }

    /// `IDXGISwapChain::GetDevice` (slot 7) for `ID3D11Device`.
    #[inline]
    fn device_d3d11(&self) -> Option<ComPtr<ID3D11Device>> {
        com_call_ptr_opt!(self.as_raw(), 7, (&IID_ID3D11DEVICE => *const Guid))
    }

    /// `IDXGISwapChain::GetDevice` (slot 7) for `ID3D12Device`.
    #[inline]
    fn device_d3d12(&self) -> Option<ComPtr<ID3D12Device>> {
        com_call_ptr_opt!(self.as_raw(), 7, (&IID_ID3D12DEVICE => *const Guid))
    }

    /// `IDXGISwapChain::Present` (slot 8).
    #[cfg(test)]
    #[inline]
    fn present(&self, sync_interval: u32, flags: u32) -> i32 {
        com_call!(self.as_raw(), 8, (sync_interval => u32, flags => u32) -> i32)
    }

    /// `IDXGISwapChain::GetBuffer` (slot 9) for `ID3D11Texture2D`.
    #[inline]
    fn get_buffer_d3d11(&self, buffer: u32) -> Option<ComPtr<ID3D11Texture2D>> {
        com_call_ptr_opt!(self.as_raw(), 9, (buffer => u32, &IID_ID3D11TEXTURE2D => *const Guid))
    }

    /// `IDXGISwapChain::GetDesc` (slot 12).
    #[inline]
    fn desc(&self) -> Result<SwapChainDesc, i32> {
        com_call_out_res!(self.as_raw(), 12, () => SwapChainDesc)
    }

    /// `IDXGISwapChain::GetContainingOutput` (slot 15).
    #[inline]
    fn containing_output(&self) -> Option<ComPtr<IDXGIOutput>> {
        com_call_ptr_opt!(self.as_raw(), 15, ())
    }

    #[inline]
    fn present_slot(&self) -> usize {
        slot(self.as_raw(), 8)
    }

    #[inline]
    fn set_fullscreen_state_slot(&self) -> usize {
        slot(self.as_raw(), 10)
    }

    #[inline]
    fn get_fullscreen_state_slot(&self) -> usize {
        slot(self.as_raw(), 11)
    }

    #[inline]
    fn resize_buffers_slot(&self) -> usize {
        slot(self.as_raw(), 13)
    }

    #[inline]
    fn resize_target_slot(&self) -> usize {
        slot(self.as_raw(), 14)
    }
}

com_slot_ext!(pub(crate) trait DxgiSwapChain1Ext for IDXGISwapChain1 {
    present1_slot => 22,
});

com_slot_ext!(pub(crate) trait DxgiSwapChain3Ext for IDXGISwapChain3 {
    set_color_space1_slot => 38,
    resize_buffers1_slot => 39,
});

#[cfg(test)]
pub(crate) trait D3d12DeviceExt {
    fn create_command_queue(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12CommandQueue>, i32>;
}

#[cfg(test)]
impl D3d12DeviceExt for ComPtr<ID3D12Device> {
    /// `ID3D12Device::CreateCommandQueue` (slot 8).
    #[inline]
    fn create_command_queue(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12CommandQueue>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            8,
            (desc.as_ptr() => *const u32, &ID3D12CommandQueue::IID => *const BaseGuid)
        )
    }
}

com_slot_ext!(pub(crate) trait DxgiFactoryExt for IDXGIFactory {
    make_window_association_slot => 8,
    create_swap_chain_slot => 10,
});

pub(crate) trait DxgiFactory1Ext {
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>>;
}

impl DxgiFactory1Ext for ComPtr<IDXGIFactory1> {
    /// `IDXGIFactory1::EnumAdapters1` (slot 12).
    #[inline]
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>> {
        com_call_ptr_opt!(self.as_raw(), 12, (index => u32))
    }
}

pub(crate) trait DxgiFactory2Ext {
    fn create_swap_chain_for_hwnd_slot(&self) -> usize;
    fn create_swap_chain_for_composition_slot(&self) -> usize;
    #[cfg(test)]
    fn create_swap_chain_for_hwnd(
        &self,
        device_or_queue: usize,
        hwnd: usize,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain>, i32>;
}

impl DxgiFactory2Ext for ComPtr<IDXGIFactory2> {
    #[inline]
    fn create_swap_chain_for_hwnd_slot(&self) -> usize {
        slot(self.as_raw(), 15)
    }

    /// `IDXGIFactory2::CreateSwapChainForComposition` (slot 24).
    #[inline]
    fn create_swap_chain_for_composition_slot(&self) -> usize {
        slot(self.as_raw(), 24)
    }

    /// `IDXGIFactory2::CreateSwapChainForHwnd` (slot 15).
    #[cfg(test)]
    #[inline]
    fn create_swap_chain_for_hwnd(
        &self,
        device_or_queue: usize,
        hwnd: usize,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            15,
            (
                device_or_queue => usize,
                hwnd => usize,
                desc.as_ptr() => *const u32,
                0 => usize,
                0 => usize,
            )
        )
    }
}

#[cfg(test)]
pub(crate) trait DxgiFactory4Ext {
    fn enum_warp_adapter(&self) -> Result<ComPtr<IDXGIAdapter>, i32>;
}

#[cfg(test)]
impl DxgiFactory4Ext for ComPtr<IDXGIFactory4> {
    /// `IDXGIFactory4::EnumWarpAdapter` (slot 27).
    #[inline]
    fn enum_warp_adapter(&self) -> Result<ComPtr<IDXGIAdapter>, i32> {
        com_call_ptr_res!(self.as_raw(), 27, (&IID_IDXGIADAPTER => *const Guid))
    }
}

/// `DXGI_ADAPTER_DESC1` (ABI-exact on x86 and x64).
#[repr(C)]
#[expect(dead_code, reason = "mirrors C ABI DXGI_ADAPTER_DESC1 layout")]
pub(crate) struct AdapterDesc1 {
    pub description: [u16; 128],
    pub vendor_id: u32,
    pub device_id: u32,
    pub sub_sys_id: u32,
    pub revision: u32,
    pub dedicated_video_memory: usize,
    pub dedicated_system_memory: usize,
    pub shared_system_memory: usize,
    pub luid_low: u32,
    pub luid_high: i32,
    pub flags: u32,
}

pub(crate) trait DxgiAdapter1Ext {
    fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>>;
    fn desc1(&self) -> Result<AdapterDesc1, i32>;
}

impl DxgiAdapter1Ext for ComPtr<IDXGIAdapter1> {
    /// `IDXGIAdapter::EnumOutputs` (slot 7).
    #[inline]
    fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>> {
        com_call_ptr_opt!(self.as_raw(), 7, (index => u32))
    }

    /// `IDXGIAdapter1::GetDesc1` (slot 10).
    #[inline]
    fn desc1(&self) -> Result<AdapterDesc1, i32> {
        com_call_out_res!(self.as_raw(), 10, () => AdapterDesc1)
    }
}

com_slot_ext!(pub(crate) trait DxgiAdapter3Ext for IDXGIAdapter3 {
    query_video_memory_info_slot => 14,
});

com_slot_ext!(pub(crate) trait DxgiOutputExt for IDXGIOutput {
    get_desc_slot => 7,
    get_display_mode_list_slot => 8,
    find_closest_matching_mode_slot => 9,
});

com_slot_ext!(pub(crate) trait DxgiOutput1Ext for IDXGIOutput1 {
    get_display_mode_list1_slot => 19,
    find_closest_matching_mode1_slot => 20,
});

#[cfg(test)]
pub(crate) trait D3d11Device1Ext {
    fn open_shared_texture_2d(
        &self,
        handle: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<ComPtr<ID3D11Texture2D>, i32>;
}

#[cfg(test)]
impl D3d11Device1Ext for ComPtr<ID3D11Device1> {
    /// `ID3D11Device1::OpenSharedResource1` (slot 48).
    #[inline]
    fn open_shared_texture_2d(
        &self,
        handle: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            48,
            (handle => windows_sys::Win32::Foundation::HANDLE, &IID_ID3D11TEXTURE2D => *const Guid)
        )
    }
}

#[cfg(test)]
pub(crate) trait D3d11Device5Ext {
    fn open_shared_fence(
        &self,
        handle: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<ComPtr<ID3D11Fence>, i32>;
}

#[cfg(test)]
impl D3d11Device5Ext for ComPtr<ID3D11Device5> {
    /// `ID3D11Device5::OpenSharedFence` (slot 67).
    #[inline]
    fn open_shared_fence(
        &self,
        handle: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<ComPtr<ID3D11Fence>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            67,
            (handle => windows_sys::Win32::Foundation::HANDLE, &ID3D11Fence::IID => *const BaseGuid)
        )
    }
}
