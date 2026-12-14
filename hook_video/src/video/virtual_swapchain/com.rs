use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_base::com::d3d11::{ID3D11Device, ID3D11Fence};
use peerparty_base::com::{ComIid, ComInterface, ComPtr, ComRef, Guid as BaseGuid, IUnknown};
use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, SLOTS};
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, ReleaseSemaphore, WaitForSingleObject,
};

use super::d3d11_ring::SharedD3d11Ring;
use super::d3d12_ring::SharedD3d12Ring;
use super::{
    Backend, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND,
    DXGI_PRESENT_TEST, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT,
    DXGI_SWAP_EFFECT_SEQUENTIAL, E_FAIL, E_INVALIDARG, E_NOINTERFACE, IID_IDXGIDEVICESUBOBJECT,
    IID_IDXGIOBJECT, IID_IDXGISWAPCHAIN, IID_IDXGISWAPCHAIN1, IID_IDXGISWAPCHAIN2,
    IID_IDXGISWAPCHAIN4, IID_IUNKNOWN, MAX_DIMENSION, PrivateData, S_OK, SLOT_WAIT_CAP_MS,
    SwapChainDesc1, VirtualSwapChainCom, d3d11_needs_copy_out, d3d11_zero_copy_pool,
    default_color_space, find_containing_output, is_bitblt_swap_effect, is_flip_swap_effect,
    is_supported_d3d11_format, is_supported_format, pick_cached_copy_slot,
    pick_next_slot_excluding, resolve_dimensions, supports_color_space, unregister_active,
    wait_for_free_slot,
};
use crate::log;
use crate::video::capture;
use crate::video::com::{
    Guid, ID3D12Device, IID_ID3D11DEVICE, IID_ID3D12COMMANDQUEUE, IID_ID3D12FENCE,
    IID_ID3D12RESOURCE, IID_IDXGISWAPCHAIN3,
};
use crate::video::dxgi::SwapChainDesc;
use crate::video::fullscreen::{FullscreenDesc, ModeDesc};
use crate::video::{d3d11, d3d12, frame};

// ---------------------------------------------------------------------------
// Virtual-swapchain-local COM interfaces, IIDs, and typed extension traits
// ---------------------------------------------------------------------------

#[inline]
pub(super) unsafe fn vtable_slot<T: ComInterface>(ptr: &ComPtr<T>, slot: usize) -> usize {
    let obj = ptr.as_raw() as *const *const usize;
    unsafe { *(*obj).add(slot) }
}

pub(super) trait ComPtrExt<T: ComInterface> {
    fn into_unknown(self) -> ComPtr<IUnknown>;
    fn as_unknown(&self) -> ComPtr<IUnknown>;
    fn query_raw(&self, iid: &Guid, out: *mut usize) -> i32;
}

impl<T: ComInterface> ComPtrExt<T> for ComPtr<T> {
    #[inline]
    fn into_unknown(self) -> ComPtr<IUnknown> {
        unsafe { ComPtr::from_raw(self.into_raw()) }.expect("ComPtr is non-null")
    }

    #[inline]
    fn as_unknown(&self) -> ComPtr<IUnknown> {
        unsafe { ComPtr::from_borrowed(self.as_raw()) }.expect("ComPtr is non-null")
    }

    #[inline]
    fn query_raw(&self, iid: &Guid, out: *mut usize) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 0));
            f(self.as_raw(), iid, out)
        }
    }
}

pub(super) fn query_d3d11_device<T: ComInterface>(obj: &ComPtr<T>) -> Option<ComPtr<ID3D11Device>> {
    let mut out = 0usize;
    let hr = obj.query_raw(&IID_ID3D11DEVICE, &mut out);
    if hr < 0 {
        return None;
    }
    unsafe { ComPtr::from_raw(out) }
}

pub(super) const fn base_guid(g: Guid) -> BaseGuid {
    BaseGuid(g.0, g.1, g.2, g.3)
}

pub(super) struct ID3D12CommandQueue;
pub(super) struct ID3D12Resource;
pub(super) struct ID3D12Fence;
pub(super) struct SharedFence;
pub(super) struct IDXGIAdapter1;
pub(super) struct IDXGIOutput;

unsafe impl ComInterface for ID3D12CommandQueue {}
unsafe impl ComInterface for ID3D12Resource {}
unsafe impl ComInterface for ID3D12Fence {}
unsafe impl ComInterface for SharedFence {}
unsafe impl ComInterface for IDXGIAdapter1 {}
unsafe impl ComInterface for IDXGIOutput {}

unsafe impl ComIid for ID3D12CommandQueue {
    const IID: BaseGuid = base_guid(IID_ID3D12COMMANDQUEUE);
}

unsafe impl ComIid for ID3D12Resource {
    const IID: BaseGuid = base_guid(IID_ID3D12RESOURCE);
}

unsafe impl ComIid for ID3D12Fence {
    const IID: BaseGuid = base_guid(IID_ID3D12FENCE);
}

pub(super) trait FenceInterface: ComInterface {}
impl FenceInterface for ID3D11Fence {}
impl FenceInterface for ID3D12Fence {}
impl FenceInterface for SharedFence {}

pub(super) trait FenceExt {
    fn completed_value_common(&self) -> u64;
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32;
    fn to_shared_fence(&self) -> ComPtr<SharedFence>;
}

impl<T: FenceInterface> FenceExt for ComPtr<T> {
    /// `ID3D11Fence::GetCompletedValue` / `ID3D12Fence::GetCompletedValue` (slot 8).
    #[inline]
    fn completed_value_common(&self) -> u64 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> u64 =
                std::mem::transmute(vtable_slot(self, 8));
            f(self.as_raw())
        }
    }

    /// `ID3D11Fence::SetEventOnCompletion` / `ID3D12Fence::SetEventOnCompletion` (slot 9).
    #[inline]
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u64, HANDLE) -> i32 =
                std::mem::transmute(vtable_slot(self, 9));
            f(self.as_raw(), value, event)
        }
    }

    #[inline]
    fn to_shared_fence(&self) -> ComPtr<SharedFence> {
        unsafe { ComPtr::from_borrowed(self.as_raw()) }.expect("ComPtr is non-null")
    }
}

pub(super) trait D3d11DeviceVscExt {
    fn device_removed_reason(&self) -> i32;
}

impl D3d11DeviceVscExt for ComPtr<ID3D11Device> {
    /// `ID3D11Device::GetDeviceRemovedReason` (slot 39).
    #[inline]
    fn device_removed_reason(&self) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 39));
            f(self.as_raw())
        }
    }
}

pub(super) trait D3d12CommandQueueExt {
    fn device(&self) -> Option<ComPtr<ID3D12Device>>;
    fn signal(&self, fence: &ComPtr<ID3D12Fence>, value: u64) -> i32;
}

impl D3d12CommandQueueExt for ComPtr<ID3D12CommandQueue> {
    /// `ID3D12DeviceChild::GetDevice` (slot 7).
    #[inline]
    fn device(&self) -> Option<ComPtr<ID3D12Device>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const BaseGuid, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 7));
            f(self.as_raw(), &ID3D12Device::IID, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `ID3D12CommandQueue::Signal` (slot 14).
    #[inline]
    fn signal(&self, fence: &ComPtr<ID3D12Fence>, value: u64) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u64) -> i32 =
                std::mem::transmute(vtable_slot(self, 14));
            f(self.as_raw(), fence.as_raw(), value)
        }
    }
}

pub(super) trait D3d12DeviceVscExt {
    fn create_committed_resource(
        &self,
        heap_props: *const super::d3d12_ring::HeapProperties,
        heap_flags: u32,
        desc: &crate::video::capture::ResourceDesc,
        initial_state: u32,
    ) -> Result<ComPtr<ID3D12Resource>, i32>;
    fn create_shared_handle<R: ComInterface>(
        &self,
        obj: &ComPtr<R>,
        access: u32,
    ) -> Result<HANDLE, i32>;
    fn create_fence(&self, initial_value: u64, flags: u32) -> Result<ComPtr<ID3D12Fence>, i32>;
    fn device_removed_reason(&self) -> i32;
}

impl D3d12DeviceVscExt for ComPtr<ID3D12Device> {
    /// `ID3D12Device::CreateCommittedResource` (slot 27).
    #[inline]
    fn create_committed_resource(
        &self,
        heap_props: *const super::d3d12_ring::HeapProperties,
        heap_flags: u32,
        desc: &crate::video::capture::ResourceDesc,
        initial_state: u32,
    ) -> Result<ComPtr<ID3D12Resource>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                *const super::d3d12_ring::HeapProperties,
                u32,
                *const crate::video::capture::ResourceDesc,
                u32,
                usize,
                *const BaseGuid,
                *mut usize,
            ) -> i32 = std::mem::transmute(vtable_slot(self, 27));
            f(
                self.as_raw(),
                heap_props,
                heap_flags,
                desc,
                initial_state,
                0,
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
    fn create_shared_handle<R: ComInterface>(
        &self,
        obj: &ComPtr<R>,
        access: u32,
    ) -> Result<HANDLE, i32> {
        let mut handle: HANDLE = std::ptr::null_mut();
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32, usize, *mut HANDLE) -> i32 =
                std::mem::transmute(vtable_slot(self, 31));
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
            let f: unsafe extern "system" fn(usize, u64, u32, *const BaseGuid, *mut usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 36));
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

    /// `ID3D12Device::GetDeviceRemovedReason` (slot 37).
    #[inline]
    fn device_removed_reason(&self) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(vtable_slot(self, 37));
            f(self.as_raw())
        }
    }
}

pub(super) trait DxgiFactory1VscExt {
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>>;
}

impl DxgiFactory1VscExt for ComPtr<peerparty_base::com::d3d11::IDXGIFactory1> {
    /// `IDXGIFactory1::EnumAdapters1` (slot 12).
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

pub(super) trait DxgiAdapter1Ext {
    fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>>;
}

impl DxgiAdapter1Ext for ComPtr<IDXGIAdapter1> {
    /// `IDXGIAdapter::EnumOutputs` (slot 7).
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
}

#[cfg(test)]
pub(super) mod test_com {
    use std::ffi::c_void;

    use peerparty_base::com::d3d11::{
        ID3D11Device, ID3D11Device5, ID3D11Fence, ID3D11ShaderResourceView,
    };
    use peerparty_base::com::{ComIid, ComInterface, ComPtr};
    use windows_sys::Win32::Foundation::HANDLE;

    use super::{BaseGuid, base_guid, vtable_slot};
    use crate::video::com::{
        Guid, ID3D11UnorderedAccessView, ID3D12CommandQueue, ID3D12Device, IID_ID3D11DEVICE1,
        IID_ID3D12COMMANDALLOCATOR, IID_ID3D12GRAPHICSCOMMANDLIST,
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

    pub(in super::super) struct ID3D11Device1;
    pub(in super::super) struct ID3D12DescriptorHeap;
    pub(in super::super) struct ID3D12CommandAllocator;
    pub(in super::super) struct ID3D12GraphicsCommandList;
    pub(in super::super) struct IDXGISwapChain4;

    unsafe impl ComInterface for ID3D11Device1 {}
    unsafe impl ComInterface for ID3D12DescriptorHeap {}
    unsafe impl ComInterface for ID3D12CommandAllocator {}
    unsafe impl ComInterface for ID3D12GraphicsCommandList {}
    unsafe impl ComInterface for IDXGISwapChain4 {}

    unsafe impl ComIid for ID3D11Device1 {
        const IID: BaseGuid = base_guid(IID_ID3D11DEVICE1);
    }
    unsafe impl ComIid for ID3D12DescriptorHeap {
        const IID: BaseGuid = IID_ID3D12DESCRIPTORHEAP;
    }
    unsafe impl ComIid for ID3D12CommandAllocator {
        const IID: BaseGuid = base_guid(IID_ID3D12COMMANDALLOCATOR);
    }
    unsafe impl ComIid for ID3D12GraphicsCommandList {
        const IID: BaseGuid = base_guid(IID_ID3D12GRAPHICSCOMMANDLIST);
    }
    unsafe impl ComIid for IDXGISwapChain4 {
        const IID: BaseGuid = base_guid(IID_IDXGISWAPCHAIN4);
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

        /// `ID3D11Device::CreateUnorderedAccessView` (slot 8) with null desc.
        #[inline]
        fn create_unordered_access_view_null<R: ComInterface>(
            &self,
            resource: &ComPtr<R>,
        ) -> Result<ComPtr<ID3D11UnorderedAccessView>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, usize, usize, *mut usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 8));
                f(self.as_raw(), resource.as_raw(), 0, &mut out)
            };
            if hr < 0 {
                return Err(hr);
            }
            unsafe { ComPtr::from_raw(out) }.ok_or(hr)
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
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    HANDLE,
                    *const BaseGuid,
                    *mut usize,
                ) -> i32 = std::mem::transmute(vtable_slot(self, 48));
                f(self.as_raw(), handle, iid, &mut out)
            };
            if hr < 0 {
                return Err(hr);
            }
            unsafe { ComPtr::from_raw(out) }.ok_or(hr)
        }
    }

    pub(in super::super) trait D3d11Device5TestExt {
        fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32>;
    }

    impl D3d11Device5TestExt for ComPtr<ID3D11Device5> {
        /// `ID3D11Device5::OpenSharedFence` (slot 67).
        #[inline]
        fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    HANDLE,
                    *const BaseGuid,
                    *mut usize,
                ) -> i32 = std::mem::transmute(vtable_slot(self, 67));
                f(self.as_raw(), handle, &ID3D11Fence::IID, &mut out)
            };
            if hr < 0 {
                return Err(hr);
            }
            unsafe { ComPtr::from_raw(out) }.ok_or(hr)
        }
    }

    pub(in super::super) trait D3d12DeviceTestExt2 {
        fn create_command_allocator(
            &self,
            kind: u32,
        ) -> Result<ComPtr<ID3D12CommandAllocator>, i32>;
        fn create_graphics_command_list(
            &self,
            node_mask: u32,
            kind: u32,
            allocator: &ComPtr<ID3D12CommandAllocator>,
        ) -> Result<ComPtr<ID3D12GraphicsCommandList>, i32>;
        fn create_descriptor_heap(
            &self,
            desc: &[u32; 4],
        ) -> Result<ComPtr<ID3D12DescriptorHeap>, i32>;
        fn create_render_target_view<R: ComInterface>(
            &self,
            resource: &ComPtr<R>,
            rtv_handle: usize,
        );
    }

    impl D3d12DeviceTestExt2 for ComPtr<ID3D12Device> {
        /// `ID3D12Device::CreateCommandAllocator` (slot 9).
        #[inline]
        fn create_command_allocator(
            &self,
            kind: u32,
        ) -> Result<ComPtr<ID3D12CommandAllocator>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, u32, *const BaseGuid, *mut usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 9));
                f(self.as_raw(), kind, &ID3D12CommandAllocator::IID, &mut out)
            };
            if hr < 0 {
                return Err(hr);
            }
            unsafe { ComPtr::from_raw(out) }.ok_or(hr)
        }

        /// `ID3D12Device::CreateGraphicsCommandList` (slot 12).
        #[inline]
        fn create_graphics_command_list(
            &self,
            node_mask: u32,
            kind: u32,
            allocator: &ComPtr<ID3D12CommandAllocator>,
        ) -> Result<ComPtr<ID3D12GraphicsCommandList>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    u32,
                    u32,
                    usize,
                    usize,
                    *const BaseGuid,
                    *mut usize,
                ) -> i32 = std::mem::transmute(vtable_slot(self, 12));
                f(
                    self.as_raw(),
                    node_mask,
                    kind,
                    allocator.as_raw(),
                    0,
                    &ID3D12GraphicsCommandList::IID,
                    &mut out,
                )
            };
            if hr < 0 {
                return Err(hr);
            }
            unsafe { ComPtr::from_raw(out) }.ok_or(hr)
        }

        /// `ID3D12Device::CreateDescriptorHeap` (slot 14).
        #[inline]
        fn create_descriptor_heap(
            &self,
            desc: &[u32; 4],
        ) -> Result<ComPtr<ID3D12DescriptorHeap>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    *const u32,
                    *const BaseGuid,
                    *mut usize,
                ) -> i32 = std::mem::transmute(vtable_slot(self, 14));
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
        #[inline]
        fn create_render_target_view<R: ComInterface>(
            &self,
            resource: &ComPtr<R>,
            rtv_handle: usize,
        ) {
            unsafe {
                let f: unsafe extern "system" fn(usize, usize, usize, usize) -> () =
                    std::mem::transmute(vtable_slot(self, 20));
                f(self.as_raw(), resource.as_raw(), 0, rtv_handle);
            }
        }
    }

    pub(in super::super) trait D3d12DescriptorHeapTestExt {
        fn cpu_handle_start(&self) -> usize;
    }

    impl D3d12DescriptorHeapTestExt for ComPtr<ID3D12DescriptorHeap> {
        /// `ID3D12DescriptorHeap::GetCPUDescriptorHandleForHeapStart` (slot 9).
        #[inline]
        fn cpu_handle_start(&self) -> usize {
            let mut handle = 0usize;
            unsafe {
                let f: unsafe extern "system" fn(usize, *mut usize) -> *mut usize =
                    std::mem::transmute(vtable_slot(self, 9));
                f(self.as_raw(), &mut handle);
            }
            handle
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
            unsafe {
                let f: unsafe extern "system" fn(usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 9));
                f(self.as_raw())
            }
        }

        /// `ID3D12GraphicsCommandList::ResourceBarrier` (slot 26).
        #[inline]
        fn resource_barrier(&self, count: u32, barriers: *const Barrier) {
            unsafe {
                let f: unsafe extern "system" fn(usize, u32, *const Barrier) -> () =
                    std::mem::transmute(vtable_slot(self, 26));
                f(self.as_raw(), count, barriers);
            }
        }

        /// `ID3D12GraphicsCommandList::ClearRenderTargetView` (slot 48).
        #[inline]
        fn clear_render_target_view(&self, rtv_handle: usize, color: &[f32; 4]) {
            unsafe {
                let f: unsafe extern "system" fn(usize, usize, *const f32, u32, usize) -> () =
                    std::mem::transmute(vtable_slot(self, 48));
                f(self.as_raw(), rtv_handle, color.as_ptr(), 0, 0);
            }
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
            unsafe {
                let f: unsafe extern "system" fn(usize, u32, *const usize) -> () =
                    std::mem::transmute(vtable_slot(self, 10));
                f(self.as_raw(), 1, &raw);
            }
        }
    }

    pub(in super::super) trait SwapChain4TestExt {
        fn set_private_data(&self, name: &Guid, data: &[u8]) -> i32;
        fn get_private_data(&self, name: &Guid, p_size: *mut u32, data: *mut c_void) -> i32;
        fn get_device_raw(&self, iid: &Guid, out: *mut usize) -> i32;
        fn present(&self, sync_interval: u32, flags: u32) -> i32;
        fn get_buffer<T: ComInterface>(
            &self,
            buffer: u32,
            iid: &BaseGuid,
        ) -> Result<ComPtr<T>, i32>;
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
            unsafe {
                let f: unsafe extern "system" fn(usize, *const Guid, u32, *const c_void) -> i32 =
                    std::mem::transmute(vtable_slot(self, 3));
                f(self.as_raw(), name, data.len() as u32, ptr)
            }
        }

        #[inline]
        fn get_private_data(&self, name: &Guid, p_size: *mut u32, data: *mut c_void) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, *const Guid, *mut u32, *mut c_void) -> i32 =
                    std::mem::transmute(vtable_slot(self, 5));
                f(self.as_raw(), name, p_size, data)
            }
        }

        #[inline]
        fn get_device_raw(&self, iid: &Guid, out: *mut usize) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 7));
                f(self.as_raw(), iid, out)
            }
        }

        #[inline]
        fn present(&self, sync_interval: u32, flags: u32) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, u32, u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 8));
                f(self.as_raw(), sync_interval, flags)
            }
        }

        #[inline]
        fn get_buffer<T: ComInterface>(
            &self,
            buffer: u32,
            iid: &BaseGuid,
        ) -> Result<ComPtr<T>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, u32, *const BaseGuid, *mut usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 9));
                f(self.as_raw(), buffer, iid, &mut out)
            };
            if hr < 0 {
                return Err(hr);
            }
            unsafe { ComPtr::from_raw(out) }.ok_or(hr)
        }

        #[inline]
        fn set_fullscreen_state(&self, fullscreen: i32, target: usize) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, i32, usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 10));
                f(self.as_raw(), fullscreen, target)
            }
        }

        #[inline]
        fn get_fullscreen_state(&self, fullscreen: *mut i32, target: *mut usize) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, *mut i32, *mut usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 11));
                f(self.as_raw(), fullscreen, target)
            }
        }

        #[inline]
        fn get_desc(&self) -> Result<SwapChainDesc, i32> {
            let mut d: SwapChainDesc = unsafe { std::mem::zeroed() };
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut SwapChainDesc) -> i32 =
                    std::mem::transmute(vtable_slot(self, 12));
                f(self.as_raw(), &mut d)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(d)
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
            unsafe {
                let f: unsafe extern "system" fn(usize, u32, u32, u32, u32, u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 13));
                f(
                    self.as_raw(),
                    buffer_count,
                    width,
                    height,
                    new_format,
                    flags,
                )
            }
        }

        #[inline]
        fn get_last_present_count(&self) -> Result<u32, i32> {
            let mut count = 0u32;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 17));
                f(self.as_raw(), &mut count)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(count)
        }

        #[inline]
        fn get_desc1(&self) -> Result<SwapChainDesc1, i32> {
            let mut d = SwapChainDesc1::default();
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut SwapChainDesc1) -> i32 =
                    std::mem::transmute(vtable_slot(self, 18));
                f(self.as_raw(), &mut d)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(d)
        }

        #[inline]
        fn get_hwnd(&self) -> Result<usize, i32> {
            let mut hwnd = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut usize) -> i32 =
                    std::mem::transmute(vtable_slot(self, 20));
                f(self.as_raw(), &mut hwnd)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(hwnd)
        }

        #[inline]
        fn set_background_color(&self, color: &[f32; 4]) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, *const [f32; 4]) -> i32 =
                    std::mem::transmute(vtable_slot(self, 25));
                f(self.as_raw(), color)
            }
        }

        #[inline]
        fn get_background_color(&self) -> Result<[f32; 4], i32> {
            let mut c = [0.0f32; 4];
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut [f32; 4]) -> i32 =
                    std::mem::transmute(vtable_slot(self, 26));
                f(self.as_raw(), &mut c)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(c)
        }

        #[inline]
        fn set_rotation(&self, rotation: u32) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 27));
                f(self.as_raw(), rotation)
            }
        }

        #[inline]
        fn get_rotation(&self) -> Result<u32, i32> {
            let mut r = 0u32;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 28));
                f(self.as_raw(), &mut r)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(r)
        }

        #[inline]
        fn set_source_size(&self, w: u32, h: u32) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, u32, u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 29));
                f(self.as_raw(), w, h)
            }
        }

        #[inline]
        fn get_source_size(&self) -> Result<(u32, u32), i32> {
            let (mut w, mut h) = (0u32, 0u32);
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut u32, *mut u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 30));
                f(self.as_raw(), &mut w, &mut h)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok((w, h))
        }

        #[inline]
        fn set_maximum_frame_latency(&self, max_latency: u32) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 31));
                f(self.as_raw(), max_latency)
            }
        }

        #[inline]
        fn get_maximum_frame_latency(&self) -> Result<u32, i32> {
            let mut lat = 0u32;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 32));
                f(self.as_raw(), &mut lat)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(lat)
        }

        #[inline]
        fn get_frame_latency_waitable_object(&self) -> HANDLE {
            unsafe {
                let f: unsafe extern "system" fn(usize) -> HANDLE =
                    std::mem::transmute(vtable_slot(self, 33));
                f(self.as_raw())
            }
        }

        #[inline]
        fn set_matrix_transform(&self, matrix: &[f32; 6]) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, *const [f32; 6]) -> i32 =
                    std::mem::transmute(vtable_slot(self, 34));
                f(self.as_raw(), matrix)
            }
        }

        #[inline]
        fn get_matrix_transform(&self) -> Result<[f32; 6], i32> {
            let mut m = [0.0f32; 6];
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, *mut [f32; 6]) -> i32 =
                    std::mem::transmute(vtable_slot(self, 35));
                f(self.as_raw(), &mut m)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(m)
        }

        #[inline]
        fn get_current_back_buffer_index(&self) -> u32 {
            unsafe {
                let f: unsafe extern "system" fn(usize) -> u32 =
                    std::mem::transmute(vtable_slot(self, 36));
                f(self.as_raw())
            }
        }

        #[inline]
        fn check_color_space_support(&self, color_space: u32) -> Result<u32, i32> {
            let mut support = 0u32;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, u32, *mut u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 37));
                f(self.as_raw(), color_space, &mut support)
            };
            if hr < 0 {
                return Err(hr);
            }
            Ok(support)
        }

        #[inline]
        fn set_color_space1(&self, color_space: u32) -> i32 {
            unsafe {
                let f: unsafe extern "system" fn(usize, u32) -> i32 =
                    std::mem::transmute(vtable_slot(self, 38));
                f(self.as_raw(), color_space)
            }
        }
    }
}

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

/// Full 41-slot COM vtable for `IDXGISwapChain4` (`IUnknown` -> `IDXGIObject` ->
/// `IDXGIDeviceSubObject` -> `IDXGISwapChain` -> `1` -> `2` -> `3` -> `4`).
#[repr(C)]
pub(super) struct SwapChain4Vtbl {
    // IUnknown (0..=2)
    pub(super) query_interface: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    pub(super) add_ref: unsafe extern "system" fn(usize) -> u32,
    pub(super) release: unsafe extern "system" fn(usize) -> u32,
    // IDXGIObject (3..=6)
    pub(super) set_private_data:
        unsafe extern "system" fn(usize, *const Guid, u32, *const c_void) -> i32,
    pub(super) set_private_data_interface:
        unsafe extern "system" fn(usize, *const Guid, usize) -> i32,
    pub(super) get_private_data:
        unsafe extern "system" fn(usize, *const Guid, *mut u32, *mut c_void) -> i32,
    pub(super) get_parent: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    // IDXGIDeviceSubObject (7)
    pub(super) get_device: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    // IDXGISwapChain (8..=17)
    pub(super) present: unsafe extern "system" fn(usize, u32, u32) -> i32,
    pub(super) get_buffer: unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32,
    pub(super) set_fullscreen_state: unsafe extern "system" fn(usize, i32, usize) -> i32,
    pub(super) get_fullscreen_state: unsafe extern "system" fn(usize, *mut i32, *mut usize) -> i32,
    pub(super) get_desc: unsafe extern "system" fn(usize, *mut SwapChainDesc) -> i32,
    pub(super) resize_buffers: unsafe extern "system" fn(usize, u32, u32, u32, u32, u32) -> i32,
    pub(super) resize_target: unsafe extern "system" fn(usize, *const ModeDesc) -> i32,
    pub(super) get_containing_output: unsafe extern "system" fn(usize, *mut usize) -> i32,
    pub(super) get_frame_statistics: unsafe extern "system" fn(usize, *mut FrameStatistics) -> i32,
    pub(super) get_last_present_count: unsafe extern "system" fn(usize, *mut u32) -> i32,
    // IDXGISwapChain1 (18..=28)
    pub(super) get_desc1: unsafe extern "system" fn(usize, *mut SwapChainDesc1) -> i32,
    pub(super) get_fullscreen_desc: unsafe extern "system" fn(usize, *mut FullscreenDesc) -> i32,
    pub(super) get_hwnd: unsafe extern "system" fn(usize, *mut usize) -> i32,
    pub(super) get_core_window: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    pub(super) present1: unsafe extern "system" fn(usize, u32, u32, usize) -> i32,
    pub(super) is_temporary_mono_supported: unsafe extern "system" fn(usize) -> i32,
    pub(super) get_restrict_to_output: unsafe extern "system" fn(usize, *mut usize) -> i32,
    pub(super) set_background_color: unsafe extern "system" fn(usize, *const [f32; 4]) -> i32,
    pub(super) get_background_color: unsafe extern "system" fn(usize, *mut [f32; 4]) -> i32,
    pub(super) set_rotation: unsafe extern "system" fn(usize, u32) -> i32,
    pub(super) get_rotation: unsafe extern "system" fn(usize, *mut u32) -> i32,
    // IDXGISwapChain2 (29..=35)
    pub(super) set_source_size: unsafe extern "system" fn(usize, u32, u32) -> i32,
    pub(super) get_source_size: unsafe extern "system" fn(usize, *mut u32, *mut u32) -> i32,
    pub(super) set_maximum_frame_latency: unsafe extern "system" fn(usize, u32) -> i32,
    pub(super) get_maximum_frame_latency: unsafe extern "system" fn(usize, *mut u32) -> i32,
    pub(super) get_frame_latency_waitable_object: unsafe extern "system" fn(usize) -> HANDLE,
    pub(super) set_matrix_transform: unsafe extern "system" fn(usize, *const [f32; 6]) -> i32,
    pub(super) get_matrix_transform: unsafe extern "system" fn(usize, *mut [f32; 6]) -> i32,
    // IDXGISwapChain3 (36..=39)
    pub(super) get_current_back_buffer_index: unsafe extern "system" fn(usize) -> u32,
    pub(super) check_color_space_support: unsafe extern "system" fn(usize, u32, *mut u32) -> i32,
    pub(super) set_color_space1: unsafe extern "system" fn(usize, u32) -> i32,
    pub(super) resize_buffers1:
        unsafe extern "system" fn(usize, u32, u32, u32, u32, u32, *const u32, *const usize) -> i32,
    // IDXGISwapChain4 (40)
    pub(super) set_hdr_meta_data: unsafe extern "system" fn(usize, u32, u32, *const c_void) -> i32,
}

const _: () = assert!(std::mem::size_of::<SwapChain4Vtbl>() == 41 * std::mem::size_of::<usize>());

pub(super) static VTABLE: SwapChain4Vtbl = SwapChain4Vtbl {
    query_interface: vsc_query_interface,
    add_ref: vsc_add_ref,
    release: vsc_release,
    set_private_data: vsc_set_private_data,
    set_private_data_interface: vsc_set_private_data_interface,
    get_private_data: vsc_get_private_data,
    get_parent: vsc_get_parent,
    get_device: vsc_get_device,
    present: vsc_present,
    get_buffer: vsc_get_buffer,
    set_fullscreen_state: vsc_set_fullscreen_state,
    get_fullscreen_state: vsc_get_fullscreen_state,
    get_desc: vsc_get_desc,
    resize_buffers: vsc_resize_buffers,
    resize_target: vsc_resize_target,
    get_containing_output: vsc_get_containing_output,
    get_frame_statistics: vsc_get_frame_statistics,
    get_last_present_count: vsc_get_last_present_count,
    get_desc1: vsc_get_desc1,
    get_fullscreen_desc: vsc_get_fullscreen_desc,
    get_hwnd: vsc_get_hwnd,
    get_core_window: vsc_get_core_window,
    present1: vsc_present1,
    is_temporary_mono_supported: vsc_is_temporary_mono_supported,
    get_restrict_to_output: vsc_get_restrict_to_output,
    set_background_color: vsc_set_background_color,
    get_background_color: vsc_get_background_color,
    set_rotation: vsc_set_rotation,
    get_rotation: vsc_get_rotation,
    set_source_size: vsc_set_source_size,
    get_source_size: vsc_get_source_size,
    set_maximum_frame_latency: vsc_set_maximum_frame_latency,
    get_maximum_frame_latency: vsc_get_maximum_frame_latency,
    get_frame_latency_waitable_object: vsc_get_frame_latency_waitable_object,
    set_matrix_transform: vsc_set_matrix_transform,
    get_matrix_transform: vsc_get_matrix_transform,
    get_current_back_buffer_index: vsc_get_current_back_buffer_index,
    check_color_space_support: vsc_check_color_space_support,
    set_color_space1: vsc_set_color_space1,
    resize_buffers1: vsc_resize_buffers1,
    set_hdr_meta_data: vsc_set_hdr_meta_data,
};

#[inline]
unsafe fn as_com<'a>(this: usize) -> Option<&'a VirtualSwapChainCom> {
    if this == 0 {
        None
    } else {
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
        unsafe { *out = 0 };
        if riid.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let iid = unsafe { *riid };
        if supports_iid(&iid) {
            com.refcount.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = this };
            S_OK
        } else {
            E_NOINTERFACE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_add_ref(this: usize) -> u32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return 0;
        };
        com.refcount.fetch_add(1, Ordering::Relaxed) + 1
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_release(this: usize) -> u32 {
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
            unsafe { drop(Box::from_raw(this as *mut VirtualSwapChainCom)) };
            0
        } else {
            prev.saturating_sub(1)
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_private_data(this: usize, name: *const Guid, size: u32, data: *const c_void) -> i32 {
        if name.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let key = unsafe { *name };
        let mut inner = crate::sys::lock(&com.inner);
        inner.private_data.retain(|(k, _)| *k != key);
        if size > 0 && !data.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
            inner.private_data.push((key, PrivateData::Bytes(slice.to_vec())));
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_private_data_interface(this: usize, name: *const Guid, unk: usize) -> i32 {
        if name.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let key = unsafe { *name };
        let mut inner = crate::sys::lock(&com.inner);
        inner.private_data.retain(|(k, _)| *k != key);
        if let Some(unk_ptr) = unsafe { ComPtr::<IUnknown>::from_borrowed(unk) } {
            inner.private_data.push((key, PrivateData::Interface(unk_ptr)));
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_private_data(this: usize, name: *const Guid, p_size: *mut u32, data: *mut c_void) -> i32 {
        if name.is_null() || p_size.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let key = unsafe { *name };
        let inner = crate::sys::lock(&com.inner);
        let Some((_, entry)) = inner.private_data.iter().find(|(k, _)| *k == key) else {
            return DXGI_ERROR_NOT_FOUND;
        };
        match entry {
            PrivateData::Bytes(bytes) => {
                let needed = bytes.len() as u32;
                if data.is_null() {
                    unsafe { *p_size = needed };
                    return S_OK;
                }
                let cap = unsafe { *p_size };
                unsafe { *p_size = needed };
                if cap < needed {
                    return DXGI_ERROR_MORE_DATA;
                }
                if !bytes.is_empty() {
                    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len()) };
                }
                S_OK
            }
            PrivateData::Interface(unk) => {
                let needed = std::mem::size_of::<usize>() as u32;
                if data.is_null() {
                    unsafe { *p_size = needed };
                    return S_OK;
                }
                let cap = unsafe { *p_size };
                unsafe { *p_size = needed };
                if cap < needed {
                    return DXGI_ERROR_MORE_DATA;
                }
                unsafe { data.cast::<usize>().write(unk.clone().into_raw()) };
                S_OK
            }
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_parent(this: usize, riid: *const Guid, out: *mut usize) -> i32 {
        if riid.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let Some(factory) = crate::sys::lock(&com.inner).factory.clone() else {
            return E_NOINTERFACE;
        };
        let iid = unsafe { *riid };
        factory.query_raw(&iid, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_device(this: usize, riid: *const Guid, out: *mut usize) -> i32 {
        if riid.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let Some(device) = crate::sys::lock(&com.inner).device.clone() else {
            return E_NOINTERFACE;
        };
        let iid = unsafe { *riid };
        device.query_raw(&iid, out)
    }
}

fn present_impl(this: usize, sync_interval: u32, flags: u32) -> i32 {
    if flags & DXGI_PRESENT_TEST != 0 {
        return S_OK;
    }
    let Some(com) = (unsafe { as_com(this) }) else {
        return E_INVALIDARG;
    };
    crate::video::presented();

    let (should_pace, fallback_sleep, waitable_sem, pending_wait) = {
        let mut inner = crate::sys::lock(&com.inner);
        let (w, h, hwnd) = (inner.desc.width, inner.desc.height, inner.hwnd);
        if w > 0 && h > 0 {
            crate::video::fullscreen::note_backbuffer_size(this, w, h);
            if crate::video::fullscreen::has_pending_resize() {
                crate::video::fullscreen::note_swapchain_present(this, w, h, hwnd);
            }
        }
        crate::video::report_viewport(w, h, hwnd, inner.backend.api_name());
        inner.ensure_reported();

        let cur = inner.current_slot;
        let hdr10 = inner.color_space == COLOR_SPACE_HDR10;
        let device_raw = inner.device.as_ref().map_or(0, ComPtr::as_raw);
        let swap_effect = inner.desc.swap_effect;
        let buf_count = (inner.desc.buffer_count as usize).clamp(1, SLOTS);
        let preserve_backbuffer =
            !inner.backend.is_d3d12() && swap_effect == DXGI_SWAP_EFFECT_SEQUENTIAL;
        let mut ring_info = None;
        let mut pub_slot = cur;
        let mut slot_pool = buf_count;
        let mut exclude_slot = None;
        let mut update_copy_slot = false;

        match &mut inner.backend {
            Backend::D3d12 {
                queue,
                ring,
                overlay,
            } => {
                if let Some(f) = frame()
                    && let Some(ring) = ring.as_ref()
                    && cur < SLOTS
                    && let Some(target_res) = ring.textures[cur].as_ref()
                {
                    let q = queue.as_ref().map_or(0, ComPtr::as_raw);
                    let renderer =
                        overlay.get_or_insert_with(|| d3d12::Renderer::new_on_queue(device_raw, q));
                    if let Some(r) = renderer.as_mut()
                        && r.draw_resource(cur, target_res.as_raw(), w, h, &f, hdr10)
                    {
                        crate::video::drew("Direct3D 12");
                    }
                }
                if let Some(ring) = ring.as_mut()
                    && cur < SLOTS
                    && let Some(content) = ring.content.as_ref()
                    && let Some(q) = queue.as_ref()
                {
                    let val = ring.last_signaled.wrapping_add(1);
                    // ID3D12CommandQueue::Signal is slot 14 (zero CopyResource, zero command list).
                    let hr = q.signal(content, val);
                    if hr < 0 {
                        if let Some(d12_dev) =
                            unsafe { ComRef::<ID3D12Device>::from_raw(device_raw) }
                        {
                            let reason = d12_dev.device_removed_reason();
                            if reason < 0 {
                                return reason;
                            }
                        }
                        return hr;
                    }
                    ring.last_signaled = val;
                    if capture::enabled() {
                        capture::publish(ring.generation, cur, val);
                    }
                    ring_info = Some((ring.generation, ring.release_completed()));
                }
            }
            Backend::D3d11 {
                ring,
                overlay,
                last_returned_slot,
                get_buffer_called_since_present,
                copy_slot,
            } => {
                let is_msaa = ring.as_ref().is_some_and(|r| r.msaa_backbuffer.is_some());
                let use_copy_out =
                    !is_msaa && d3d11_needs_copy_out(swap_effect, *get_buffer_called_since_present);
                if is_msaa {
                    slot_pool = SLOTS;
                    pub_slot = cur;
                } else if use_copy_out {
                    slot_pool = SLOTS;
                    exclude_slot = Some(*last_returned_slot);
                    update_copy_slot = true;
                    pub_slot = if let Some(r) = ring.as_ref() {
                        let live = capture::compositor_live();
                        let ring_gen = r.generation;
                        let rel_done = r.release_completed();
                        pick_cached_copy_slot(*copy_slot, *last_returned_slot, live, |s| {
                            capture::is_slot_busy_for(ring_gen, s, rel_done)
                        })
                    } else {
                        pick_cached_copy_slot(*copy_slot, *last_returned_slot, false, |_| false)
                    };
                } else {
                    slot_pool = d3d11_zero_copy_pool(swap_effect, buf_count as u32);
                }
                if let Some(ring) = ring.as_mut()
                    && pub_slot < SLOTS
                {
                    if let Some(msaa) = ring.msaa_backbuffer.as_ref() {
                        if let Some(dst_tex) = ring.textures[pub_slot].as_ref() {
                            ring.ctx
                                .resolve_subresource(dst_tex, 0, msaa, 0, ring.format);
                        }
                    } else if use_copy_out
                        && let (Some(src_tex), Some(dst_tex)) = (
                            ring.textures[*last_returned_slot].as_ref(),
                            ring.textures[pub_slot].as_ref(),
                        )
                        && src_tex != dst_tex
                    {
                        ring.ctx.copy_resource(dst_tex, src_tex);
                    }
                    if let Some(f) = frame()
                        && let Some(tex) = ring.textures[pub_slot].as_ref()
                    {
                        let renderer =
                            overlay.get_or_insert_with(|| d3d11::Renderer::new(device_raw));
                        if let Some(r) = renderer.as_mut() {
                            if ring.overlay_rtvs[pub_slot].is_none() {
                                ring.overlay_rtvs[pub_slot] = r.rtv_for_tex(tex);
                            }
                            if let Some(rtv) = ring.overlay_rtvs[pub_slot].as_ref() {
                                r.hdr10 = hdr10;
                                r.draw_rtv(rtv, w, h, &f);
                                crate::video::drew("Direct3D 11");
                            }
                        }
                    }
                    if let Some(content) = ring.content.as_ref() {
                        let val = ring.last_signaled.wrapping_add(1);
                        let hr = ring.ctx4.signal(content, val);
                        if hr < 0 {
                            if let Some(d11_dev) =
                                unsafe { ComRef::<ID3D11Device>::from_raw(device_raw) }
                            {
                                let reason = d11_dev.device_removed_reason();
                                if reason < 0 {
                                    return reason;
                                }
                            }
                            return hr;
                        }
                        ring.ctx.flush();
                        ring.last_signaled = val;
                        if capture::enabled() {
                            capture::publish(ring.generation, pub_slot, val);
                        }
                        ring_info = Some((ring.generation, ring.release_completed()));
                    }
                }
                *get_buffer_called_since_present = false;
            }
        }

        inner.present_count = inner.present_count.wrapping_add(1);
        if update_copy_slot && !preserve_backbuffer {
            // Keep GetCurrentBackBufferIndex() strictly within 0..buf_count even when cached-RTV
            // copies ping-pong across the full 3-slot shared ring. For BitBlt SEQUENTIAL,
            // current_slot stays pinned to buffer 0's retained texture.
            inner.current_slot = (cur + 1) % buf_count;
        }
        let mut pending_wait = None;
        if let Some((generation, rel_done)) = ring_info {
            let live = capture::compositor_live();
            if let Some(next) =
                pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, live, |s| {
                    capture::is_slot_busy_for(generation, s, rel_done)
                })
            {
                if update_copy_slot {
                    if let Backend::D3d11 { copy_slot, .. } = &mut inner.backend {
                        *copy_slot = next;
                    }
                } else {
                    inner.current_slot = next;
                }
            } else {
                // Compositor is live and holding all other candidate slots (typically 2-buffer swapchain):
                // wait briefly outside the lock so we never deadlock or tear.
                let rel_fence = inner.backend.release_fence();
                pending_wait = Some((
                    pub_slot,
                    slot_pool,
                    exclude_slot,
                    update_copy_slot,
                    generation,
                    rel_fence,
                    inner.slot_event,
                ));
            }
        } else {
            let next =
                pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, false, |_| false)
                    .unwrap_or((pub_slot + 1) % slot_pool);
            if update_copy_slot {
                if let Backend::D3d11 { copy_slot, .. } = &mut inner.backend {
                    *copy_slot = next;
                }
            } else {
                inner.current_slot = next;
            }
        }

        let should_pace = capture::pacing_wanted();
        let fallback_sleep = if !should_pace && sync_interval > 0 {
            let interval = Duration::from_micros(16_667 * u64::from(sync_interval.min(4)));
            let now = Instant::now();
            let sleep = match inner.last_vsync_at {
                Some(prev) => {
                    let target = prev + interval;
                    if target > now {
                        target - now
                    } else {
                        Duration::ZERO
                    }
                }
                None => Duration::ZERO,
            };
            inner.last_vsync_at = Some(now + sleep);
            sleep
        } else {
            inner.last_vsync_at = None;
            Duration::ZERO
        };
        (
            should_pace,
            fallback_sleep,
            inner.waitable_sem,
            pending_wait,
        )
    };

    if let Some((
        pub_slot,
        slot_pool,
        exclude_slot,
        update_copy_slot,
        generation,
        rel_fence,
        slot_event,
    )) = pending_wait
    {
        let chosen = wait_for_free_slot(
            pub_slot,
            slot_pool,
            exclude_slot,
            generation,
            rel_fence.as_ref(),
            slot_event,
            Duration::from_millis(SLOT_WAIT_CAP_MS),
        );
        drop(rel_fence);
        let next = chosen.unwrap_or_else(|| {
            pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, false, |_| false)
                .unwrap_or((pub_slot + 1) % slot_pool)
        });
        let mut inner = crate::sys::lock(&com.inner);
        if inner.backend.current_generation() == Some(generation) {
            if update_copy_slot {
                if let Backend::D3d11 { copy_slot, .. } = &mut inner.backend {
                    *copy_slot = next;
                }
            } else {
                inner.current_slot = next;
            }
        }
    }

    if should_pace {
        capture::pace();
    } else if fallback_sleep > Duration::ZERO {
        std::thread::sleep(fallback_sleep);
    }

    if !waitable_sem.is_null() {
        unsafe { ReleaseSemaphore(waitable_sem, 1, std::ptr::null_mut()) };
    }
    S_OK
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_present(this: usize, sync_interval: u32, flags: u32) -> i32 {
        present_impl(this, sync_interval, flags)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_present1(this: usize, sync_interval: u32, flags: u32, _params: usize) -> i32 {
        present_impl(this, sync_interval, flags)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_buffer(this: usize, buffer: u32, riid: *const Guid, out: *mut usize) -> i32 {
        if riid.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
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
                        .and_then(|r| r.textures[buffer as usize].as_ref())
                        .map(ComPtrExt::as_unknown)
                }
                Backend::D3d11 { ring, last_returned_slot, get_buffer_called_since_present, .. } => {
                    // In D3D11, only buffer 0 is accessible and it always refers to
                    // the current back buffer (or the internal MSAA backbuffer when sample_count > 1).
                    if buffer != 0 || cur_slot >= SLOTS {
                        return DXGI_ERROR_INVALID_CALL;
                    }
                    let tex = ring.as_ref().and_then(|r| {
                        r.msaa_backbuffer
                            .as_ref()
                            .or_else(|| r.textures[cur_slot].as_ref())
                    });
                    if tex.is_some() {
                        *last_returned_slot = cur_slot;
                        *get_buffer_called_since_present = true;
                    }
                    tex.map(ComPtrExt::as_unknown)
                }
            }
        };
        let Some(res) = res else {
            return DXGI_ERROR_INVALID_CALL;
        };
        let iid = unsafe { *riid };
        res.query_raw(&iid, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_fullscreen_state(this: usize, fullscreen: i32, _target: usize) -> i32 {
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
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let (want_fs, factory) = {
            let inner = crate::sys::lock(&com.inner);
            (inner.want_fullscreen, inner.factory.clone())
        };
        if !fullscreen.is_null() {
            unsafe { *fullscreen = i32::from(want_fs) };
        }
        if !target.is_null() {
            let out = if want_fs {
                find_containing_output(factory.as_ref()).map_or(0, ComPtr::into_raw)
            } else {
                0
            };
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
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let inner = crate::sys::lock(&com.inner);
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

fn resize_impl(
    this: usize,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: u32,
    flags: u32,
    queues: *const usize,
) -> i32 {
    let Some(com) = (unsafe { as_com(this) }) else {
        return E_INVALIDARG;
    };
    let (resolved_w, resolved_h, hwnd) = {
        let mut inner = crate::sys::lock(&com.inner);
        let new_count = if buffer_count == 0 {
            inner.desc.buffer_count
        } else {
            buffer_count
        };
        let min_count = if inner.backend.is_d3d12() || is_flip_swap_effect(inner.desc.swap_effect) {
            2
        } else {
            1
        };
        if !(min_count..=SLOTS as u32).contains(&new_count) {
            return DXGI_ERROR_INVALID_CALL;
        }
        let Some((rw, rh)) = resolve_dimensions(inner.hwnd, width, height).or_else(|| {
            (inner.desc.width > 0 && inner.desc.height > 0)
                .then_some((inner.desc.width, inner.desc.height))
        }) else {
            return DXGI_ERROR_INVALID_CALL;
        };
        if !(1..=MAX_DIMENSION).contains(&rw) || !(1..=MAX_DIMENSION).contains(&rh) {
            return DXGI_ERROR_INVALID_CALL;
        }
        let fmt = if new_format == 0 {
            inner.desc.format
        } else {
            new_format
        };
        let fmt_ok = if inner.backend.is_d3d12() {
            is_supported_format(fmt)
        } else {
            is_supported_d3d11_format(fmt)
        };
        if !fmt_ok {
            return DXGI_ERROR_INVALID_CALL;
        }
        let keep_win = crate::video::fullscreen::keep_windowed();
        let eff_flags = crate::video::fullscreen::keep_flags(flags, keep_win);
        let device_raw = inner.device.as_ref().map_or(0, ComPtr::as_raw);
        let usage = inner.desc.buffer_usage;
        let sample_count = inner.desc.sample_count;
        let sample_quality = inner.desc.sample_quality;

        // Allocate the new ring before mutating queue/overlay state so a failure leaves
        // the existing swapchain intact.
        match &mut inner.backend {
            Backend::D3d12 {
                queue,
                ring,
                overlay,
            } => {
                let Some(dev_ref) = (unsafe { ComRef::<ID3D12Device>::from_raw(device_raw) })
                else {
                    return E_FAIL;
                };
                let Some(new_ring) = SharedD3d12Ring::new(&dev_ref, rw, rh, fmt, usage) else {
                    return E_FAIL;
                };
                // Release overlay wrappers before dropping the old backbuffers.
                if let Some(Some(r)) = overlay {
                    r.release_buffers();
                }
                if !queues.is_null() {
                    let first_q = unsafe { *queues };
                    if let Some(q_ref) = unsafe { ComRef::<IUnknown>::from_raw(first_q) }
                        && let Some(q) = q_ref.query::<ID3D12CommandQueue>()
                        && queue.as_ref() != Some(&q)
                    {
                        let q_raw = q.as_raw();
                        *queue = Some(q);
                        *overlay = None;
                        d3d12::note_swap(this, q_raw);
                    }
                }
                // Drop old ring (waits briefly for GPU idle and retires old NT handles).
                *ring = Some(new_ring);
            }
            Backend::D3d11 {
                ring,
                last_returned_slot,
                get_buffer_called_since_present,
                copy_slot,
                ..
            } => {
                let Some(dev_ref) = (unsafe { ComRef::<ID3D11Device>::from_raw(device_raw) })
                else {
                    return E_FAIL;
                };
                let Some(new_ring) = SharedD3d11Ring::new(
                    &dev_ref,
                    rw,
                    rh,
                    fmt,
                    usage,
                    sample_count,
                    sample_quality,
                ) else {
                    return E_FAIL;
                };
                // Drop old ring (waits briefly for GPU idle, releases cached overlay RTVs, retires NT handles).
                *ring = Some(new_ring);
                *last_returned_slot = 0;
                *get_buffer_called_since_present = false;
                *copy_slot = 1 % SLOTS;
            }
        }

        if capture::typeless(fmt) != capture::typeless(inner.desc.format)
            || !supports_color_space(fmt, inner.color_space)
        {
            inner.color_space = default_color_space(fmt);
        }

        inner.desc.buffer_count = new_count;
        inner.desc.width = rw;
        inner.desc.height = rh;
        inner.desc.format = fmt;
        inner.desc.flags = eff_flags;
        inner.source_size = (rw, rh);
        inner.current_slot = 0;
        inner.reported_epoch = 0;
        inner.ensure_reported();
        (rw, rh, inner.hwnd)
    };

    if width > 0 && height > 0 {
        crate::video::fullscreen::note_backbuffer_size(this, resolved_w, resolved_h);
        crate::video::fullscreen::note_requested(this, resolved_w, resolved_h, hwnd, "DXGI");
    } else {
        crate::video::fullscreen::cancel_pending_resize(this);
    }
    S_OK
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_resize_buffers(
        this: usize,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
    ) -> i32 {
        resize_impl(this, buffer_count, width, height, new_format, flags, std::ptr::null())
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_resize_buffers1(
        this: usize,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
        _node_mask: *const u32,
        queues: *const usize,
    ) -> i32 {
        resize_impl(this, buffer_count, width, height, new_format, flags, queues)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_resize_target(_this: usize, _mode: *const ModeDesc) -> i32 {
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_containing_output(this: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let factory = crate::sys::lock(&com.inner).factory.clone();
        let Some(output) = find_containing_output(factory.as_ref()) else {
            return DXGI_ERROR_NOT_FOUND;
        };
        unsafe { *out = output.into_raw() };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_frame_statistics(this: usize, stats: *mut FrameStatistics) -> i32 {
        if stats.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let count = crate::sys::lock(&com.inner).present_count;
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
    unsafe extern "system" fn vsc_get_last_present_count(this: usize, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).present_count };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_desc1(this: usize, out: *mut SwapChainDesc1) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).desc };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_fullscreen_desc(this: usize, out: *mut FullscreenDesc) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let inner = crate::sys::lock(&com.inner);
        let mut fs = inner.fs_desc;
        fs.windowed = i32::from(!inner.want_fullscreen);
        unsafe { *out = fs };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_hwnd(this: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).hwnd };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_core_window(_this: usize, _riid: *const Guid, out: *mut usize) -> i32 {
        if !out.is_null() {
            unsafe { *out = 0 };
        }
        DXGI_ERROR_INVALID_CALL
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_is_temporary_mono_supported(_this: usize) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_restrict_to_output(_this: usize, out: *mut usize) -> i32 {
        if !out.is_null() {
            unsafe { *out = 0 };
        }
        DXGI_ERROR_NOT_FOUND
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_background_color(this: usize, color: *const [f32; 4]) -> i32 {
        if color.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        crate::sys::lock(&com.inner).background_color = unsafe { *color };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_background_color(this: usize, color: *mut [f32; 4]) -> i32 {
        if color.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *color = crate::sys::lock(&com.inner).background_color };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_rotation(this: usize, rotation: u32) -> i32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        crate::sys::lock(&com.inner).rotation = rotation;
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_rotation(this: usize, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).rotation };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_source_size(this: usize, width: u32, height: u32) -> i32 {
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
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let (w, h) = crate::sys::lock(&com.inner).source_size;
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
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let mut inner = crate::sys::lock(&com.inner);
        let prev = inner.max_frame_latency;
        inner.max_frame_latency = max_latency;
        if !inner.waitable_sem.is_null() {
            if max_latency > prev {
                unsafe { ReleaseSemaphore(inner.waitable_sem, (max_latency - prev) as i32, std::ptr::null_mut()) };
            } else if max_latency < prev {
                for _ in 0..(prev - max_latency) {
                    unsafe { WaitForSingleObject(inner.waitable_sem, 0) };
                }
            }
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_maximum_frame_latency(this: usize, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).max_frame_latency };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_frame_latency_waitable_object(this: usize) -> HANDLE {
        let Some(com) = (unsafe { as_com(this) }) else {
            return std::ptr::null_mut();
        };
        let sem = crate::sys::lock(&com.inner).waitable_sem;
        if sem.is_null() {
            return std::ptr::null_mut();
        }
        let mut dup: HANDLE = std::ptr::null_mut();
        let proc = unsafe { GetCurrentProcess() };
        let ok = unsafe { DuplicateHandle(proc, sem, proc, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok != 0 { dup } else { std::ptr::null_mut() }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_matrix_transform(this: usize, matrix: *const [f32; 6]) -> i32 {
        if matrix.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        crate::sys::lock(&com.inner).matrix = unsafe { *matrix };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_matrix_transform(this: usize, matrix: *mut [f32; 6]) -> i32 {
        if matrix.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *matrix = crate::sys::lock(&com.inner).matrix };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_current_back_buffer_index(this: usize) -> u32 {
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
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let format = crate::sys::lock(&com.inner).desc.format;
        let flags = if supports_color_space(format, color_space) {
            DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT
        } else {
            0
        };
        unsafe { *out = flags };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_color_space1(this: usize, color_space: u32) -> i32 {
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

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_hdr_meta_data(_this: usize, _meta_type: u32, _size: u32, _meta: *const c_void) -> i32 {
        S_OK
    }
}
