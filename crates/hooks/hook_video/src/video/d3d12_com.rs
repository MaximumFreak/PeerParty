//! Typed Direct3D 12, D3D11On12, and DXGI swap-chain COM interface markers and vtable
//! extension traits backed by [`peerparty_base::com::ComPtr`] / [`peerparty_base::com::ComRef`].
//!
//! Only the interfaces and vtable slots actually called by `d3d12.rs`, `capture/d3d12.rs`,
//! and `capture/tests.rs` are declared here so non-test builds stay warning-free under
//! `-D dead_code`.

use peerparty_base::com::d3d11::ID3D11Texture2D;
use peerparty_base::com::{ComIid, ComInterface, ComPtr, Guid};
use windows_sys::Win32::Foundation::HANDLE;

use super::super::capture::ResourceDesc;
use super::super::com::{
    self, com_call, com_call_ptr_opt, com_call_ptr_res, com_call_sret, com_interfaces,
};

#[cfg(test)]
use peerparty_base::com::d3d11::{ID3D11Device5, ID3D11Fence, IDXGIAdapter};

#[repr(C)]
pub(crate) struct HeapProperties {
    pub(crate) kind: u32,
    pub(crate) cpu_page: u32,
    pub(crate) pool: u32,
    pub(crate) creation_mask: u32,
    pub(crate) visible_mask: u32,
}

#[repr(C)]
pub(crate) struct Barrier {
    pub(crate) kind: u32,
    pub(crate) flags: u32,
    pub(crate) resource: usize,
    pub(crate) subresource: u32,
    pub(crate) before: u32,
    pub(crate) after: u32,
}

const fn base_guid(g: com::Guid) -> Guid {
    Guid(g.0, g.1, g.2, g.3)
}

const IID_ID3D11TEXTURE2D: Guid = base_guid(com::IID_ID3D11TEXTURE2D);

// --- Interface marker types ---

com_interfaces! {
    pub(crate) struct ID3D12Device = base_guid(com::IID_ID3D12DEVICE);
    pub(crate) struct ID3D12CommandQueue = base_guid(com::IID_ID3D12COMMANDQUEUE);
    pub(crate) struct ID3D12Resource = base_guid(com::IID_ID3D12RESOURCE);
    pub(crate) struct ID3D12Fence = base_guid(com::IID_ID3D12FENCE);
    pub(crate) struct ID3D12CommandAllocator = base_guid(com::IID_ID3D12COMMANDALLOCATOR);
    pub(crate) struct ID3D12GraphicsCommandList = base_guid(com::IID_ID3D12GRAPHICSCOMMANDLIST);
    pub(crate) struct ID3D11On12Device = base_guid(com::IID_ID3D11ON12DEVICE);
    pub(crate) struct IDXGISwapChain3 = base_guid(com::IID_IDXGISWAPCHAIN3);
    #[cfg(test)]
    pub(crate) struct ID3D12DescriptorHeap = Guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    );
    #[cfg(test)]
    pub(crate) struct IDXGIFactory4 = Guid(
        0x1bc6ea02,
        0xef36,
        0x464f,
        [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
    );
    #[cfg(test)]
    pub(crate) struct ID3D11Device1 = Guid(
        0xa04bfb29,
        0x08ef,
        0x43d6,
        [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86],
    );
}

// --- ID3D12Device ---

pub(crate) trait D3d12DeviceExt {
    fn create_command_queue(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12CommandQueue>, i32>;

    fn create_command_allocator(&self, kind: u32) -> Result<ComPtr<ID3D12CommandAllocator>, i32>;

    fn create_command_list(
        &self,
        node_mask: u32,
        kind: u32,
        allocator: &ComPtr<ID3D12CommandAllocator>,
        initial_state: usize,
    ) -> Result<ComPtr<ID3D12GraphicsCommandList>, i32>;

    fn create_committed_resource(
        &self,
        heap: &HeapProperties,
        heap_flags: u32,
        desc: &ResourceDesc,
        initial_state: u32,
        optimized_clear_value: usize,
    ) -> Result<ComPtr<ID3D12Resource>, i32>;

    fn create_shared_handle<O: ComInterface>(
        &self,
        obj: &ComPtr<O>,
        access: u32,
    ) -> Result<HANDLE, i32>;

    fn create_fence(&self, initial_value: u64, flags: u32) -> Result<ComPtr<ID3D12Fence>, i32>;

    #[cfg(test)]
    fn create_descriptor_heap(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12DescriptorHeap>, i32>;

    #[cfg(test)]
    fn create_render_target_view(
        &self,
        resource: &ComPtr<ID3D12Resource>,
        desc: usize,
        dest_descriptor: usize,
    );
}

impl D3d12DeviceExt for ComPtr<ID3D12Device> {
    /// `ID3D12Device::CreateCommandQueue` (slot 8).
    #[inline]
    fn create_command_queue(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12CommandQueue>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            8,
            (desc.as_ptr() => *const u32, &ID3D12CommandQueue::IID => *const Guid)
        )
    }

    /// `ID3D12Device::CreateCommandAllocator` (slot 9).
    #[inline]
    fn create_command_allocator(&self, kind: u32) -> Result<ComPtr<ID3D12CommandAllocator>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            9,
            (kind => u32, &ID3D12CommandAllocator::IID => *const Guid)
        )
    }

    /// `ID3D12Device::CreateCommandList` (slot 12).
    #[inline]
    fn create_command_list(
        &self,
        node_mask: u32,
        kind: u32,
        allocator: &ComPtr<ID3D12CommandAllocator>,
        initial_state: usize,
    ) -> Result<ComPtr<ID3D12GraphicsCommandList>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            12,
            (
                node_mask => u32,
                kind => u32,
                allocator.as_raw() => usize,
                initial_state => usize,
                &ID3D12GraphicsCommandList::IID => *const Guid,
            )
        )
    }

    /// `ID3D12Device::CreateCommittedResource` (slot 27).
    #[inline]
    fn create_committed_resource(
        &self,
        heap: &HeapProperties,
        heap_flags: u32,
        desc: &ResourceDesc,
        initial_state: u32,
        optimized_clear_value: usize,
    ) -> Result<ComPtr<ID3D12Resource>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            27,
            (
                heap => *const HeapProperties,
                heap_flags => u32,
                desc => *const ResourceDesc,
                initial_state => u32,
                optimized_clear_value => usize,
                &ID3D12Resource::IID => *const Guid,
            )
        )
    }

    /// `ID3D12Device::CreateSharedHandle` (slot 31).
    #[inline]
    fn create_shared_handle<O: ComInterface>(
        &self,
        obj: &ComPtr<O>,
        access: u32,
    ) -> Result<HANDLE, i32> {
        let mut handle: HANDLE = std::ptr::null_mut();
        let hr = com_call!(
            self.as_raw(),
            31,
            (obj.as_raw() => usize, 0 => usize, access => u32, 0 => usize, &mut handle => *mut HANDLE) -> i32
        );
        if hr < 0 {
            return Err(hr);
        }
        if handle.is_null() {
            return Err(crate::video::E_POINTER);
        }
        Ok(handle)
    }

    /// `ID3D12Device::CreateFence` (slot 36).
    #[inline]
    fn create_fence(&self, initial_value: u64, flags: u32) -> Result<ComPtr<ID3D12Fence>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            36,
            (initial_value => u64, flags => u32, &ID3D12Fence::IID => *const Guid)
        )
    }

    /// `ID3D12Device::CreateDescriptorHeap` (slot 14).
    #[cfg(test)]
    #[inline]
    fn create_descriptor_heap(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12DescriptorHeap>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            14,
            (desc.as_ptr() => *const u32, &ID3D12DescriptorHeap::IID => *const Guid)
        )
    }

    /// `ID3D12Device::CreateRenderTargetView` (slot 20).
    #[cfg(test)]
    #[inline]
    fn create_render_target_view(
        &self,
        resource: &ComPtr<ID3D12Resource>,
        desc: usize,
        dest_descriptor: usize,
    ) {
        com_call!(
            self.as_raw(),
            20,
            (resource.as_raw() => usize, desc => usize, dest_descriptor => usize)
        );
    }
}

// --- ID3D12CommandQueue ---

pub(crate) trait D3d12CommandQueueExt {
    fn device(&self) -> Option<ComPtr<ID3D12Device>>;
    fn execute_command_list(&self, list: &ComPtr<ID3D12GraphicsCommandList>);
    fn signal(&self, fence: &ComPtr<ID3D12Fence>, value: u64) -> i32;
    fn desc(&self) -> [u32; 4];
}

impl D3d12CommandQueueExt for ComPtr<ID3D12CommandQueue> {
    /// `ID3D12DeviceChild::GetDevice` (slot 7).
    #[inline]
    fn device(&self) -> Option<ComPtr<ID3D12Device>> {
        com_call_ptr_opt!(self.as_raw(), 7, (&ID3D12Device::IID => *const Guid))
    }

    /// `ID3D12CommandQueue::ExecuteCommandLists` (slot 10) for a single command list.
    #[inline]
    fn execute_command_list(&self, list: &ComPtr<ID3D12GraphicsCommandList>) {
        let raw = list.as_raw();
        com_call!(self.as_raw(), 10, (1 => u32, &raw => *const usize));
    }

    /// `ID3D12CommandQueue::Signal` (slot 14).
    #[inline]
    fn signal(&self, fence: &ComPtr<ID3D12Fence>, value: u64) -> i32 {
        com_call!(self.as_raw(), 14, (fence.as_raw() => usize, value => u64) -> i32)
    }

    /// `ID3D12CommandQueue::GetDesc` (slot 18).
    #[inline]
    fn desc(&self) -> [u32; 4] {
        com_call_sret!(self.as_raw(), 18 => [u32; 4])
    }
}

// --- ID3D12Resource ---

pub(crate) trait D3d12ResourceExt {
    fn desc(&self) -> ResourceDesc;
}

impl D3d12ResourceExt for ComPtr<ID3D12Resource> {
    /// `ID3D12Resource::GetDesc` (slot 10).
    #[inline]
    fn desc(&self) -> ResourceDesc {
        com_call_sret!(self.as_raw(), 10 => ResourceDesc)
    }
}

// --- ID3D12Fence ---

pub(crate) trait D3d12FenceExt {
    fn completed_value(&self) -> u64;
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32;
}

impl D3d12FenceExt for ComPtr<ID3D12Fence> {
    /// `ID3D12Fence::GetCompletedValue` (slot 8).
    #[inline]
    fn completed_value(&self) -> u64 {
        com_call!(self.as_raw(), 8, () -> u64)
    }

    /// `ID3D12Fence::SetEventOnCompletion` (slot 9).
    #[inline]
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32 {
        com_call!(self.as_raw(), 9, (value => u64, event => HANDLE) -> i32)
    }
}

// --- ID3D12CommandAllocator ---

pub(crate) trait D3d12CommandAllocatorExt {
    fn reset(&self) -> i32;
}

impl D3d12CommandAllocatorExt for ComPtr<ID3D12CommandAllocator> {
    /// `ID3D12CommandAllocator::Reset` (slot 8).
    #[inline]
    fn reset(&self) -> i32 {
        com_call!(self.as_raw(), 8, () -> i32)
    }
}

// --- ID3D12GraphicsCommandList ---

pub(crate) trait D3d12GraphicsCommandListExt {
    fn close(&self) -> i32;
    fn reset(&self, allocator: &ComPtr<ID3D12CommandAllocator>, initial_state: usize) -> i32;
    fn copy_resource(&self, dst: &ComPtr<ID3D12Resource>, src: &ComPtr<ID3D12Resource>);
    fn resource_barrier(&self, barriers: &[Barrier]);
    #[cfg(test)]
    fn clear_render_target_view(&self, rtv: usize, color: &[f32; 4]);
}

impl D3d12GraphicsCommandListExt for ComPtr<ID3D12GraphicsCommandList> {
    /// `ID3D12GraphicsCommandList::Close` (slot 9).
    #[inline]
    fn close(&self) -> i32 {
        com_call!(self.as_raw(), 9, () -> i32)
    }

    /// `ID3D12GraphicsCommandList::Reset` (slot 10).
    #[inline]
    fn reset(&self, allocator: &ComPtr<ID3D12CommandAllocator>, initial_state: usize) -> i32 {
        com_call!(self.as_raw(), 10, (allocator.as_raw() => usize, initial_state => usize) -> i32)
    }

    /// `ID3D12GraphicsCommandList::CopyResource` (slot 17).
    #[inline]
    fn copy_resource(&self, dst: &ComPtr<ID3D12Resource>, src: &ComPtr<ID3D12Resource>) {
        com_call!(self.as_raw(), 17, (dst.as_raw() => usize, src.as_raw() => usize));
    }

    /// `ID3D12GraphicsCommandList::ResourceBarrier` (slot 26).
    #[inline]
    fn resource_barrier(&self, barriers: &[Barrier]) {
        com_call!(self.as_raw(), 26, (barriers.len() as u32 => u32, barriers.as_ptr() => *const Barrier));
    }

    /// `ID3D12GraphicsCommandList::ClearRenderTargetView` (slot 48).
    #[cfg(test)]
    #[inline]
    fn clear_render_target_view(&self, rtv: usize, color: &[f32; 4]) {
        com_call!(self.as_raw(), 48, (rtv => usize, color.as_ptr() => *const f32, 0 => u32, 0 => usize));
    }
}

// --- ID3D11On12Device ---

pub(crate) trait D3d11On12DeviceExt {
    fn create_wrapped_resource(
        &self,
        resource: &ComPtr<ID3D12Resource>,
        flags: &[u32; 4],
        in_state: u32,
        out_state: u32,
    ) -> Option<ComPtr<ID3D11Texture2D>>;

    fn release_wrapped_resources(&self, tex: &ComPtr<ID3D11Texture2D>);
    fn acquire_wrapped_resources(&self, tex: &ComPtr<ID3D11Texture2D>);
}

impl D3d11On12DeviceExt for ComPtr<ID3D11On12Device> {
    /// `ID3D11On12Device::CreateWrappedResource` (slot 3).
    #[inline]
    fn create_wrapped_resource(
        &self,
        resource: &ComPtr<ID3D12Resource>,
        flags: &[u32; 4],
        in_state: u32,
        out_state: u32,
    ) -> Option<ComPtr<ID3D11Texture2D>> {
        com_call_ptr_opt!(
            self.as_raw(),
            3,
            (
                resource.as_raw() => usize,
                flags.as_ptr() => *const u32,
                in_state => u32,
                out_state => u32,
                &IID_ID3D11TEXTURE2D => *const Guid,
            )
        )
    }

    /// `ID3D11On12Device::ReleaseWrappedResources` (slot 4) for a single resource.
    #[inline]
    fn release_wrapped_resources(&self, tex: &ComPtr<ID3D11Texture2D>) {
        let raw = tex.as_raw();
        com_call!(self.as_raw(), 4, (&raw => *const usize, 1 => u32));
    }

    /// `ID3D11On12Device::AcquireWrappedResources` (slot 5) for a single resource.
    #[inline]
    fn acquire_wrapped_resources(&self, tex: &ComPtr<ID3D11Texture2D>) {
        let raw = tex.as_raw();
        com_call!(self.as_raw(), 5, (&raw => *const usize, 1 => u32));
    }
}

// --- IDXGISwapChain3 ---

pub(crate) trait DxgiSwapChain3Ext {
    fn buffer<T: ComIid>(&self, index: u32) -> Option<ComPtr<T>>;
    fn current_back_buffer_index(&self) -> u32;
}

impl DxgiSwapChain3Ext for ComPtr<IDXGISwapChain3> {
    /// `IDXGISwapChain::GetBuffer` (slot 9).
    #[inline]
    fn buffer<T: ComIid>(&self, index: u32) -> Option<ComPtr<T>> {
        com_call_ptr_opt!(self.as_raw(), 9, (index => u32, &T::IID => *const Guid))
    }

    /// `IDXGISwapChain3::GetCurrentBackBufferIndex` (slot 36).
    #[inline]
    fn current_back_buffer_index(&self) -> u32 {
        com_call!(self.as_raw(), 36, () -> u32)
    }
}

// --- Test-only extensions ---

#[cfg(test)]
pub(crate) trait D3d12DescriptorHeapExt {
    fn cpu_descriptor_handle_for_heap_start(&self) -> usize;
}

#[cfg(test)]
impl D3d12DescriptorHeapExt for ComPtr<ID3D12DescriptorHeap> {
    /// `ID3D12DescriptorHeap::GetCPUDescriptorHandleForHeapStart` (slot 9).
    #[inline]
    fn cpu_descriptor_handle_for_heap_start(&self) -> usize {
        com_call_sret!(self.as_raw(), 9 => usize)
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
        const IID_IDXGIADAPTER: Guid = Guid(
            0x2411e7e1,
            0x12ac,
            0x4ccf,
            [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
        );
        com_call_ptr_res!(self.as_raw(), 27, (&IID_IDXGIADAPTER => *const Guid))
    }
}

#[cfg(test)]
pub(crate) trait D3d11Device1Ext {
    fn open_shared_texture(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Texture2D>, i32>;
}

#[cfg(test)]
impl D3d11Device1Ext for ComPtr<ID3D11Device1> {
    /// `ID3D11Device1::OpenSharedResource1` (slot 48) for `ID3D11Texture2D`.
    #[inline]
    fn open_shared_texture(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            48,
            (handle => HANDLE, &IID_ID3D11TEXTURE2D => *const Guid)
        )
    }
}

#[cfg(test)]
pub(crate) trait D3d11Device5Ext {
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32>;
}

#[cfg(test)]
impl D3d11Device5Ext for ComPtr<ID3D11Device5> {
    /// `ID3D11Device5::OpenSharedFence` (slot 67).
    #[inline]
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            67,
            (handle => HANDLE, &ID3D11Fence::IID => *const Guid)
        )
    }
}
