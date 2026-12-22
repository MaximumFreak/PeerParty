use std::ffi::c_void;

use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11Fence, ID3D11ShaderResourceView,
};
use peerparty_base::com::{ComIid, ComInterface, ComPtr, Guid as BaseGuid};
use windows_sys::Win32::Foundation::HANDLE;

use super::base_guid;
use crate::video::com::{
    Guid, ID3D11UnorderedAccessView, ID3D12CommandQueue, ID3D12Device, IID_ID3D11DEVICE1,
    IID_ID3D12COMMANDALLOCATOR, IID_ID3D12GRAPHICSCOMMANDLIST, com_call, com_call_out_res,
    com_call_ptr_res, com_call_sret, com_interfaces,
};
use crate::video::dxgi::SwapChainDesc;
use crate::video::virtual_swapchain::{IID_IDXGISWAPCHAIN4, SwapChainDesc1};

pub(in super::super) const IID_ID3D11TEXTURE2D: BaseGuid =
    base_guid(crate::video::com::IID_ID3D11TEXTURE2D);

const IID_ID3D12DESCRIPTORHEAP: BaseGuid = BaseGuid(
    0x8efb471d,
    0x616c,
    0x4f49,
    [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
);

#[repr(C)]
pub(in super::super) struct Barrier {
    pub kind: u32,
    pub flags: u32,
    pub resource: usize,
    pub subresource: u32,
    pub before: u32,
    pub after: u32,
}

com_interfaces! {
    pub(in super::super) struct ID3D11Device1 = base_guid(IID_ID3D11DEVICE1);
    pub(in super::super) struct ID3D12DescriptorHeap = IID_ID3D12DESCRIPTORHEAP;
    pub(in super::super) struct ID3D12CommandAllocator = base_guid(IID_ID3D12COMMANDALLOCATOR);
    pub(in super::super) struct ID3D12GraphicsCommandList = base_guid(IID_ID3D12GRAPHICSCOMMANDLIST);
    pub(in super::super) struct IDXGISwapChain4 = base_guid(IID_IDXGISWAPCHAIN4);
}

pub(in super::super) trait D3d11DeviceTestExt {
    fn create_shader_resource_view_with_desc<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
        desc: &[u32; 6],
    ) -> Result<ComPtr<ID3D11ShaderResourceView>, i32>;
    fn create_unordered_access_view_null<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
    ) -> Result<ComPtr<ID3D11UnorderedAccessView>, i32>;
}

impl D3d11DeviceTestExt for ComPtr<ID3D11Device> {
    /// `ID3D11Device::CreateShaderResourceView` (slot 7) with explicit desc.
    #[inline]
    fn create_shader_resource_view_with_desc<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
        desc: &[u32; 6],
    ) -> Result<ComPtr<ID3D11ShaderResourceView>, i32> {
        com_call_ptr_res!(self.as_raw(), 7, (resource.as_raw() => usize, desc.as_ptr() => *const u32))
    }

    /// `ID3D11Device::CreateUnorderedAccessView` (slot 8) with null desc.
    #[inline]
    fn create_unordered_access_view_null<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
    ) -> Result<ComPtr<ID3D11UnorderedAccessView>, i32> {
        com_call_ptr_res!(self.as_raw(), 8, (resource.as_raw() => usize, 0 => usize))
    }
}

pub(in super::super) trait D3d11Device1TestExt {
    fn open_shared_resource1<T: ComInterface>(
        &self,
        handle: HANDLE,
        iid: &BaseGuid,
    ) -> Result<ComPtr<T>, i32>;
}

impl D3d11Device1TestExt for ComPtr<ID3D11Device1> {
    /// `ID3D11Device1::OpenSharedResource1` (slot 48).
    #[inline]
    fn open_shared_resource1<T: ComInterface>(
        &self,
        handle: HANDLE,
        iid: &BaseGuid,
    ) -> Result<ComPtr<T>, i32> {
        com_call_ptr_res!(self.as_raw(), 48, (handle => HANDLE, iid => *const BaseGuid))
    }
}

pub(in super::super) trait D3d11Device5TestExt {
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32>;
}

impl D3d11Device5TestExt for ComPtr<ID3D11Device5> {
    /// `ID3D11Device5::OpenSharedFence` (slot 67).
    #[inline]
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32> {
        com_call_ptr_res!(self.as_raw(), 67, (handle => HANDLE, &ID3D11Fence::IID => *const BaseGuid))
    }
}

pub(in super::super) trait D3d12DeviceTestExt2 {
    fn create_command_allocator(&self, kind: u32) -> Result<ComPtr<ID3D12CommandAllocator>, i32>;
    fn create_graphics_command_list(
        &self,
        node_mask: u32,
        kind: u32,
        allocator: &ComPtr<ID3D12CommandAllocator>,
    ) -> Result<ComPtr<ID3D12GraphicsCommandList>, i32>;
    fn create_descriptor_heap(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12DescriptorHeap>, i32>;
    fn create_render_target_view<R: ComInterface>(&self, resource: &ComPtr<R>, rtv_handle: usize);
}

impl D3d12DeviceTestExt2 for ComPtr<ID3D12Device> {
    /// `ID3D12Device::CreateCommandAllocator` (slot 9).
    #[inline]
    fn create_command_allocator(&self, kind: u32) -> Result<ComPtr<ID3D12CommandAllocator>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            9,
            (kind => u32, &ID3D12CommandAllocator::IID => *const BaseGuid)
        )
    }

    /// `ID3D12Device::CreateGraphicsCommandList` (slot 12).
    #[inline]
    fn create_graphics_command_list(
        &self,
        node_mask: u32,
        kind: u32,
        allocator: &ComPtr<ID3D12CommandAllocator>,
    ) -> Result<ComPtr<ID3D12GraphicsCommandList>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            12,
            (
                node_mask => u32,
                kind => u32,
                allocator.as_raw() => usize,
                0 => usize,
                &ID3D12GraphicsCommandList::IID => *const BaseGuid,
            )
        )
    }

    /// `ID3D12Device::CreateDescriptorHeap` (slot 14).
    #[inline]
    fn create_descriptor_heap(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12DescriptorHeap>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            14,
            (desc.as_ptr() => *const u32, &ID3D12DescriptorHeap::IID => *const BaseGuid)
        )
    }

    /// `ID3D12Device::CreateRenderTargetView` (slot 20).
    #[inline]
    fn create_render_target_view<R: ComInterface>(&self, resource: &ComPtr<R>, rtv_handle: usize) {
        com_call!(self.as_raw(), 20, (resource.as_raw() => usize, 0 => usize, rtv_handle => usize));
    }
}

pub(in super::super) trait D3d12DescriptorHeapTestExt {
    fn cpu_handle_start(&self) -> usize;
}

impl D3d12DescriptorHeapTestExt for ComPtr<ID3D12DescriptorHeap> {
    /// `ID3D12DescriptorHeap::GetCPUDescriptorHandleForHeapStart` (slot 9).
    #[inline]
    fn cpu_handle_start(&self) -> usize {
        com_call_sret!(self.as_raw(), 9 => usize)
    }
}

pub(in super::super) trait D3d12GraphicsCommandListTestExt {
    fn close(&self) -> i32;
    fn resource_barrier(&self, count: u32, barriers: *const Barrier);
    fn clear_render_target_view(&self, rtv_handle: usize, color: &[f32; 4]);
}

impl D3d12GraphicsCommandListTestExt for ComPtr<ID3D12GraphicsCommandList> {
    /// `ID3D12GraphicsCommandList::Close` (slot 9).
    #[inline]
    fn close(&self) -> i32 {
        com_call!(self.as_raw(), 9, () -> i32)
    }

    /// `ID3D12GraphicsCommandList::ResourceBarrier` (slot 26).
    #[inline]
    fn resource_barrier(&self, count: u32, barriers: *const Barrier) {
        com_call!(self.as_raw(), 26, (count => u32, barriers => *const Barrier));
    }

    /// `ID3D12GraphicsCommandList::ClearRenderTargetView` (slot 48).
    #[inline]
    fn clear_render_target_view(&self, rtv_handle: usize, color: &[f32; 4]) {
        com_call!(self.as_raw(), 48, (rtv_handle => usize, color.as_ptr() => *const f32, 0 => u32, 0 => usize));
    }
}

pub(in super::super) trait D3d12CommandQueueTestExt {
    fn execute_command_list(&self, list: &ComPtr<ID3D12GraphicsCommandList>);
}

impl D3d12CommandQueueTestExt for ComPtr<ID3D12CommandQueue> {
    /// `ID3D12CommandQueue::ExecuteCommandLists` (slot 10).
    #[inline]
    fn execute_command_list(&self, list: &ComPtr<ID3D12GraphicsCommandList>) {
        let raw = list.as_raw();
        com_call!(self.as_raw(), 10, (1 => u32, &raw => *const usize));
    }
}

pub(in super::super) trait SwapChain4TestExt {
    fn set_private_data(&self, name: &Guid, data: &[u8]) -> i32;
    fn get_private_data(&self, name: &Guid, p_size: *mut u32, data: *mut c_void) -> i32;
    fn get_device_raw(&self, iid: &Guid, out: *mut usize) -> i32;
    fn present(&self, sync_interval: u32, flags: u32) -> i32;
    fn get_buffer<T: ComInterface>(&self, buffer: u32, iid: &BaseGuid) -> Result<ComPtr<T>, i32>;
    fn set_fullscreen_state(&self, fullscreen: i32, target: usize) -> i32;
    fn get_fullscreen_state(&self, fullscreen: *mut i32, target: *mut usize) -> i32;
    fn get_desc(&self) -> Result<SwapChainDesc, i32>;
    fn resize_buffers(
        &self,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
    ) -> i32;
    fn get_last_present_count(&self) -> Result<u32, i32>;
    fn get_desc1(&self) -> Result<SwapChainDesc1, i32>;
    fn get_hwnd(&self) -> Result<usize, i32>;
    fn set_background_color(&self, color: &[f32; 4]) -> i32;
    fn get_background_color(&self) -> Result<[f32; 4], i32>;
    fn set_rotation(&self, rotation: u32) -> i32;
    fn get_rotation(&self) -> Result<u32, i32>;
    fn set_source_size(&self, w: u32, h: u32) -> i32;
    fn get_source_size(&self) -> Result<(u32, u32), i32>;
    fn set_maximum_frame_latency(&self, max_latency: u32) -> i32;
    fn get_maximum_frame_latency(&self) -> Result<u32, i32>;
    fn get_frame_latency_waitable_object(&self) -> HANDLE;
    fn set_matrix_transform(&self, matrix: &[f32; 6]) -> i32;
    fn get_matrix_transform(&self) -> Result<[f32; 6], i32>;
    fn get_current_back_buffer_index(&self) -> u32;
    fn check_color_space_support(&self, color_space: u32) -> Result<u32, i32>;
    fn set_color_space1(&self, color_space: u32) -> i32;
}

impl SwapChain4TestExt for ComPtr<IDXGISwapChain4> {
    #[inline]
    fn set_private_data(&self, name: &Guid, data: &[u8]) -> i32 {
        let ptr = if data.is_empty() {
            std::ptr::null()
        } else {
            data.as_ptr().cast()
        };
        com_call!(self.as_raw(), 3, (name => *const Guid, data.len() as u32 => u32, ptr => *const c_void) -> i32)
    }

    #[inline]
    fn get_private_data(&self, name: &Guid, p_size: *mut u32, data: *mut c_void) -> i32 {
        com_call!(self.as_raw(), 5, (name => *const Guid, p_size => *mut u32, data => *mut c_void) -> i32)
    }

    #[inline]
    fn get_device_raw(&self, iid: &Guid, out: *mut usize) -> i32 {
        com_call!(self.as_raw(), 7, (iid => *const Guid, out => *mut usize) -> i32)
    }

    #[inline]
    fn present(&self, sync_interval: u32, flags: u32) -> i32 {
        com_call!(self.as_raw(), 8, (sync_interval => u32, flags => u32) -> i32)
    }

    #[inline]
    fn get_buffer<T: ComInterface>(&self, buffer: u32, iid: &BaseGuid) -> Result<ComPtr<T>, i32> {
        com_call_ptr_res!(self.as_raw(), 9, (buffer => u32, iid => *const BaseGuid))
    }

    #[inline]
    fn set_fullscreen_state(&self, fullscreen: i32, target: usize) -> i32 {
        com_call!(self.as_raw(), 10, (fullscreen => i32, target => usize) -> i32)
    }

    #[inline]
    fn get_fullscreen_state(&self, fullscreen: *mut i32, target: *mut usize) -> i32 {
        com_call!(self.as_raw(), 11, (fullscreen => *mut i32, target => *mut usize) -> i32)
    }

    #[inline]
    fn get_desc(&self) -> Result<SwapChainDesc, i32> {
        com_call_out_res!(self.as_raw(), 12, () => SwapChainDesc)
    }

    #[inline]
    fn resize_buffers(
        &self,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
    ) -> i32 {
        com_call!(
            self.as_raw(),
            13,
            (buffer_count => u32, width => u32, height => u32, new_format => u32, flags => u32) -> i32
        )
    }

    #[inline]
    fn get_last_present_count(&self) -> Result<u32, i32> {
        com_call_out_res!(self.as_raw(), 17, () => u32)
    }

    #[inline]
    fn get_desc1(&self) -> Result<SwapChainDesc1, i32> {
        com_call_out_res!(self.as_raw(), 18, () => SwapChainDesc1)
    }

    #[inline]
    fn get_hwnd(&self) -> Result<usize, i32> {
        com_call_out_res!(self.as_raw(), 20, () => usize)
    }

    #[inline]
    fn set_background_color(&self, color: &[f32; 4]) -> i32 {
        com_call!(self.as_raw(), 25, (color => *const [f32; 4]) -> i32)
    }

    #[inline]
    fn get_background_color(&self) -> Result<[f32; 4], i32> {
        com_call_out_res!(self.as_raw(), 26, () => [f32; 4])
    }

    #[inline]
    fn set_rotation(&self, rotation: u32) -> i32 {
        com_call!(self.as_raw(), 27, (rotation => u32) -> i32)
    }

    #[inline]
    fn get_rotation(&self) -> Result<u32, i32> {
        com_call_out_res!(self.as_raw(), 28, () => u32)
    }

    #[inline]
    fn set_source_size(&self, w: u32, h: u32) -> i32 {
        com_call!(self.as_raw(), 29, (w => u32, h => u32) -> i32)
    }

    #[inline]
    fn get_source_size(&self) -> Result<(u32, u32), i32> {
        let (mut w, mut h) = (0u32, 0u32);
        let hr = com_call!(self.as_raw(), 30, (&mut w => *mut u32, &mut h => *mut u32) -> i32);
        if hr < 0 {
            return Err(hr);
        }
        Ok((w, h))
    }

    #[inline]
    fn set_maximum_frame_latency(&self, max_latency: u32) -> i32 {
        com_call!(self.as_raw(), 31, (max_latency => u32) -> i32)
    }

    #[inline]
    fn get_maximum_frame_latency(&self) -> Result<u32, i32> {
        com_call_out_res!(self.as_raw(), 32, () => u32)
    }

    #[inline]
    fn get_frame_latency_waitable_object(&self) -> HANDLE {
        com_call!(self.as_raw(), 33, () -> HANDLE)
    }

    #[inline]
    fn set_matrix_transform(&self, matrix: &[f32; 6]) -> i32 {
        com_call!(self.as_raw(), 34, (matrix => *const [f32; 6]) -> i32)
    }

    #[inline]
    fn get_matrix_transform(&self) -> Result<[f32; 6], i32> {
        com_call_out_res!(self.as_raw(), 35, () => [f32; 6])
    }

    #[inline]
    fn get_current_back_buffer_index(&self) -> u32 {
        com_call!(self.as_raw(), 36, () -> u32)
    }

    #[inline]
    fn check_color_space_support(&self, color_space: u32) -> Result<u32, i32> {
        com_call_out_res!(self.as_raw(), 37, (color_space => u32) => u32)
    }

    #[inline]
    fn set_color_space1(&self, color_space: u32) -> i32 {
        com_call!(self.as_raw(), 38, (color_space => u32) -> i32)
    }
}
