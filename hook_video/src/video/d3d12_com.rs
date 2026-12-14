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
use super::super::com;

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

const IID_ID3D11TEXTURE2D: Guid = Guid(
    0x6f15aaf2,
    0xd208,
    0x4e89,
    [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
);

// --- Interface marker types ---

pub(crate) struct ID3D12Device;
pub(crate) struct ID3D12CommandQueue;
pub(crate) struct ID3D12Resource;
pub(crate) struct ID3D12Fence;
pub(crate) struct ID3D12CommandAllocator;
pub(crate) struct ID3D12GraphicsCommandList;
pub(crate) struct ID3D11On12Device;
pub(crate) struct IDXGISwapChain3;
#[cfg(test)]
pub(crate) struct ID3D12DescriptorHeap;
#[cfg(test)]
pub(crate) struct IDXGIFactory4;
#[cfg(test)]
pub(crate) struct ID3D11Device1;

unsafe impl ComInterface for ID3D12Device {}
unsafe impl ComInterface for ID3D12CommandQueue {}
unsafe impl ComInterface for ID3D12Resource {}
unsafe impl ComInterface for ID3D12Fence {}
unsafe impl ComInterface for ID3D12CommandAllocator {}
unsafe impl ComInterface for ID3D12GraphicsCommandList {}
unsafe impl ComInterface for ID3D11On12Device {}
unsafe impl ComInterface for IDXGISwapChain3 {}
#[cfg(test)]
unsafe impl ComInterface for ID3D12DescriptorHeap {}
#[cfg(test)]
unsafe impl ComInterface for IDXGIFactory4 {}
#[cfg(test)]
unsafe impl ComInterface for ID3D11Device1 {}

unsafe impl ComIid for ID3D12Device {
    const IID: Guid = Guid(
        0x189819f1,
        0x1db6,
        0x4b57,
        [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
    );
}

unsafe impl ComIid for ID3D12CommandQueue {
    const IID: Guid = Guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    );
}

unsafe impl ComIid for ID3D12Resource {
    const IID: Guid = Guid(
        0x696442be,
        0xa72e,
        0x4059,
        [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
    );
}

unsafe impl ComIid for ID3D12Fence {
    const IID: Guid = Guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    );
}

unsafe impl ComIid for ID3D12CommandAllocator {
    const IID: Guid = base_guid(com::IID_ID3D12COMMANDALLOCATOR);
}

unsafe impl ComIid for ID3D12GraphicsCommandList {
    const IID: Guid = base_guid(com::IID_ID3D12GRAPHICSCOMMANDLIST);
}

unsafe impl ComIid for ID3D11On12Device {
    const IID: Guid = base_guid(com::IID_ID3D11ON12DEVICE);
}

unsafe impl ComIid for IDXGISwapChain3 {
    const IID: Guid = Guid(
        0x94d99bdb,
        0xf1f8,
        0x4ab0,
        [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1],
    );
}

#[cfg(test)]
unsafe impl ComIid for ID3D12DescriptorHeap {
    const IID: Guid = Guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    );
}

#[cfg(test)]
unsafe impl ComIid for IDXGIFactory4 {
    const IID: Guid = Guid(
        0x1bc6ea02,
        0xef36,
        0x464f,
        [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
    );
}

#[cfg(test)]
unsafe impl ComIid for ID3D11Device1 {
    const IID: Guid = Guid(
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 8));
            f(
                self.as_raw(),
                desc.as_ptr(),
                &ID3D12CommandQueue::IID,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D12Device::CreateCommandAllocator` (slot 9).
    #[inline]
    fn create_command_allocator(&self, kind: u32) -> Result<ComPtr<ID3D12CommandAllocator>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 9));
            f(self.as_raw(), kind, &ID3D12CommandAllocator::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                u32,
                u32,
                usize,
                usize,
                *const Guid,
                *mut usize,
            ) -> i32 = std::mem::transmute(com::slot(self.as_raw(), 12));
            f(
                self.as_raw(),
                node_mask,
                kind,
                allocator.as_raw(),
                initial_state,
                &ID3D12GraphicsCommandList::IID,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                *const HeapProperties,
                u32,
                *const ResourceDesc,
                u32,
                usize,
                *const Guid,
                *mut usize,
            ) -> i32 = std::mem::transmute(com::slot(self.as_raw(), 27));
            f(
                self.as_raw(),
                heap,
                heap_flags,
                desc,
                initial_state,
                optimized_clear_value,
                &ID3D12Resource::IID,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D12Device::CreateSharedHandle` (slot 31).
    #[inline]
    fn create_shared_handle<O: ComInterface>(
        &self,
        obj: &ComPtr<O>,
        access: u32,
    ) -> Result<HANDLE, i32> {
        let mut handle: HANDLE = std::ptr::null_mut();
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32, usize, *mut HANDLE) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 31));
            f(self.as_raw(), obj.as_raw(), 0, access, 0, &mut handle)
        };
        if hr < 0 || handle.is_null() {
            return Err(hr);
        }
        Ok(handle)
    }

    /// `ID3D12Device::CreateFence` (slot 36).
    #[inline]
    fn create_fence(&self, initial_value: u64, flags: u32) -> Result<ComPtr<ID3D12Fence>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u64, u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 36));
            f(
                self.as_raw(),
                initial_value,
                flags,
                &ID3D12Fence::IID,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D12Device::CreateDescriptorHeap` (slot 14).
    #[cfg(test)]
    #[inline]
    fn create_descriptor_heap(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12DescriptorHeap>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 14));
            f(
                self.as_raw(),
                desc.as_ptr(),
                &ID3D12DescriptorHeap::IID,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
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
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, usize) -> () =
                std::mem::transmute(com::slot(self.as_raw(), 20));
            f(self.as_raw(), resource.as_raw(), desc, dest_descriptor);
        }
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 7));
            f(self.as_raw(), &ID3D12Device::IID, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `ID3D12CommandQueue::ExecuteCommandLists` (slot 10) for a single command list.
    #[inline]
    fn execute_command_list(&self, list: &ComPtr<ID3D12GraphicsCommandList>) {
        let raw = list.as_raw();
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const usize) -> () =
                std::mem::transmute(com::slot(self.as_raw(), 10));
            f(self.as_raw(), 1, &raw);
        }
    }

    /// `ID3D12CommandQueue::Signal` (slot 14).
    #[inline]
    fn signal(&self, fence: &ComPtr<ID3D12Fence>, value: u64) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u64) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 14));
            f(self.as_raw(), fence.as_raw(), value)
        }
    }

    /// `ID3D12CommandQueue::GetDesc` (slot 18).
    #[inline]
    fn desc(&self) -> [u32; 4] {
        let mut desc = [0u32; 4];
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut u32) -> *mut u32 =
                std::mem::transmute(com::slot(self.as_raw(), 18));
            f(self.as_raw(), desc.as_mut_ptr());
        }
        desc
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
        let mut desc: ResourceDesc = unsafe { std::mem::zeroed() };
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut ResourceDesc) -> *mut ResourceDesc =
                std::mem::transmute(com::slot(self.as_raw(), 10));
            f(self.as_raw(), &mut desc);
        }
        desc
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
        unsafe {
            let f: unsafe extern "system" fn(usize) -> u64 =
                std::mem::transmute(com::slot(self.as_raw(), 8));
            f(self.as_raw())
        }
    }

    /// `ID3D12Fence::SetEventOnCompletion` (slot 9).
    #[inline]
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u64, HANDLE) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 9));
            f(self.as_raw(), value, event)
        }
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
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 8));
            f(self.as_raw())
        }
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
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 9));
            f(self.as_raw())
        }
    }

    /// `ID3D12GraphicsCommandList::Reset` (slot 10).
    #[inline]
    fn reset(&self, allocator: &ComPtr<ID3D12CommandAllocator>, initial_state: usize) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 10));
            f(self.as_raw(), allocator.as_raw(), initial_state)
        }
    }

    /// `ID3D12GraphicsCommandList::CopyResource` (slot 17).
    #[inline]
    fn copy_resource(&self, dst: &ComPtr<ID3D12Resource>, src: &ComPtr<ID3D12Resource>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize) -> () =
                std::mem::transmute(com::slot(self.as_raw(), 17));
            f(self.as_raw(), dst.as_raw(), src.as_raw());
        }
    }

    /// `ID3D12GraphicsCommandList::ResourceBarrier` (slot 26).
    #[inline]
    fn resource_barrier(&self, barriers: &[Barrier]) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const Barrier) -> () =
                std::mem::transmute(com::slot(self.as_raw(), 26));
            f(self.as_raw(), barriers.len() as u32, barriers.as_ptr());
        }
    }

    /// `ID3D12GraphicsCommandList::ClearRenderTargetView` (slot 48).
    #[cfg(test)]
    #[inline]
    fn clear_render_target_view(&self, rtv: usize, color: &[f32; 4]) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const f32, u32, usize) -> () =
                std::mem::transmute(com::slot(self.as_raw(), 48));
            f(self.as_raw(), rtv, color.as_ptr(), 0, 0);
        }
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                usize,
                *const u32,
                u32,
                u32,
                *const Guid,
                *mut usize,
            ) -> i32 = std::mem::transmute(com::slot(self.as_raw(), 3));
            f(
                self.as_raw(),
                resource.as_raw(),
                flags.as_ptr(),
                in_state,
                out_state,
                &IID_ID3D11TEXTURE2D,
                &mut out,
            )
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `ID3D11On12Device::ReleaseWrappedResources` (slot 4) for a single resource.
    #[inline]
    fn release_wrapped_resources(&self, tex: &ComPtr<ID3D11Texture2D>) {
        let raw = tex.as_raw();
        unsafe {
            let f: unsafe extern "system" fn(usize, *const usize, u32) -> () =
                std::mem::transmute(com::slot(self.as_raw(), 4));
            f(self.as_raw(), &raw, 1);
        }
    }

    /// `ID3D11On12Device::AcquireWrappedResources` (slot 5) for a single resource.
    #[inline]
    fn acquire_wrapped_resources(&self, tex: &ComPtr<ID3D11Texture2D>) {
        let raw = tex.as_raw();
        unsafe {
            let f: unsafe extern "system" fn(usize, *const usize, u32) -> () =
                std::mem::transmute(com::slot(self.as_raw(), 5));
            f(self.as_raw(), &raw, 1);
        }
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 9));
            f(self.as_raw(), index, &T::IID, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDXGISwapChain3::GetCurrentBackBufferIndex` (slot 36).
    #[inline]
    fn current_back_buffer_index(&self) -> u32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> u32 =
                std::mem::transmute(com::slot(self.as_raw(), 36));
            f(self.as_raw())
        }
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
        let mut handle = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize) -> *mut usize =
                std::mem::transmute(com::slot(self.as_raw(), 9));
            f(self.as_raw(), &mut handle);
        }
        handle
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 27));
            f(self.as_raw(), &IID_IDXGIADAPTER, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 48));
            f(self.as_raw(), handle, &IID_ID3D11TEXTURE2D, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(com::slot(self.as_raw(), 67));
            f(self.as_raw(), handle, &ID3D11Fence::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}
