use peerparty_base::com::d3d11::{ID3D11Device, ID3D11Fence};
use peerparty_base::com::{ComIid, ComInterface, ComPtr, Guid as BaseGuid, IUnknown};
use windows_sys::Win32::Foundation::HANDLE;

use crate::video::com::{
    Guid, ID3D12Device, IID_ID3D11DEVICE, IID_ID3D12COMMANDQUEUE, IID_ID3D12FENCE,
    IID_ID3D12RESOURCE, com_call, com_call_ptr_opt, com_call_ptr_res, com_interfaces,
};

// ---------------------------------------------------------------------------
// Virtual-swapchain-local COM interfaces, IIDs, and typed extension traits
// ---------------------------------------------------------------------------

pub(in crate::video::virtual_swapchain) trait ComPtrExt<T: ComInterface> {
    fn into_unknown(self) -> ComPtr<IUnknown>;
    fn as_unknown(&self) -> ComPtr<IUnknown>;
    fn query_raw(&self, iid: &Guid, out: *mut usize) -> i32;
}

impl<T: ComInterface> ComPtrExt<T> for ComPtr<T> {
    #[inline]
    fn into_unknown(self) -> ComPtr<IUnknown> {
        #[expect(
            clippy::expect_used,
            reason = "ComPtr invariant guarantees non-null raw pointer"
        )]
        // SAFETY: `self.into_raw()` transfers ownership of a valid COM interface pointer (every
        // COM interface inherits `IUnknown`), so adopting it as `ComPtr<IUnknown>` preserves
        // the reference count and vtable prefix.
        unsafe { ComPtr::from_raw(self.into_raw()) }.expect("ComPtr is non-null")
    }

    #[inline]
    fn as_unknown(&self) -> ComPtr<IUnknown> {
        #[expect(
            clippy::expect_used,
            reason = "ComPtr invariant guarantees non-null raw pointer"
        )]
        // SAFETY: `self.as_raw()` is a live COM interface pointer (inheriting `IUnknown`);
        // `from_borrowed` calls `AddRef` so the returned `ComPtr` holds an independent ref.
        unsafe { ComPtr::from_borrowed(self.as_raw()) }.expect("ComPtr is non-null")
    }

    #[inline]
    fn query_raw(&self, iid: &Guid, out: *mut usize) -> i32 {
        com_call!(self.as_raw(), 0, (iid => *const Guid, out => *mut usize) -> i32)
    }
}

pub(in crate::video::virtual_swapchain) fn query_d3d11_device<T: ComInterface>(
    obj: &ComPtr<T>,
) -> Option<ComPtr<ID3D11Device>> {
    let mut out = 0usize;
    let hr = obj.query_raw(&IID_ID3D11DEVICE, &mut out);
    if hr < 0 {
        return None;
    }
    // SAFETY: `QueryInterface` succeeded (`hr >= 0`) for `IID_ID3D11DEVICE`, transferring
    // ownership of one `ID3D11Device` reference in `out` (or null).
    unsafe { ComPtr::from_raw(out) }
}

pub(in crate::video::virtual_swapchain) const fn base_guid(g: Guid) -> BaseGuid {
    BaseGuid(g.0, g.1, g.2, g.3)
}

com_interfaces! {
    pub(in crate::video::virtual_swapchain) struct ID3D12CommandQueue = base_guid(IID_ID3D12COMMANDQUEUE);
    pub(in crate::video::virtual_swapchain) struct ID3D12Resource = base_guid(IID_ID3D12RESOURCE);
    pub(in crate::video::virtual_swapchain) struct ID3D12Fence = base_guid(IID_ID3D12FENCE);
    pub(in crate::video::virtual_swapchain) struct SharedFence;
    pub(in crate::video::virtual_swapchain) struct IDXGIAdapter1;
    pub(in crate::video::virtual_swapchain) struct IDXGIOutput;
}

pub(in crate::video::virtual_swapchain) trait FenceInterface:
    ComInterface
{
}
impl FenceInterface for ID3D11Fence {}
impl FenceInterface for ID3D12Fence {}
impl FenceInterface for SharedFence {}

pub(in crate::video::virtual_swapchain) trait FenceExt {
    fn completed_value_common(&self) -> u64;
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32;
    fn to_shared_fence(&self) -> ComPtr<SharedFence>;
}

impl<T: FenceInterface> FenceExt for ComPtr<T> {
    /// `ID3D11Fence::GetCompletedValue` / `ID3D12Fence::GetCompletedValue` (slot 8).
    #[inline]
    fn completed_value_common(&self) -> u64 {
        com_call!(self.as_raw(), 8, () -> u64)
    }

    /// `ID3D11Fence::SetEventOnCompletion` / `ID3D12Fence::SetEventOnCompletion` (slot 9).
    #[inline]
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32 {
        com_call!(self.as_raw(), 9, (value => u64, event => HANDLE) -> i32)
    }

    #[inline]
    fn to_shared_fence(&self) -> ComPtr<SharedFence> {
        #[expect(
            clippy::expect_used,
            reason = "ComPtr invariant guarantees non-null raw pointer"
        )]
        // SAFETY: `T: FenceInterface` restricts this to `ID3D11Fence`/`ID3D12Fence`/
        // `SharedFence`, which share vtable slots 8/9; `from_borrowed` adds an owning ref.
        unsafe { ComPtr::from_borrowed(self.as_raw()) }.expect("ComPtr is non-null")
    }
}

pub(in crate::video::virtual_swapchain) trait D3d11DeviceVscExt {
    fn device_removed_reason(&self) -> i32;
}

impl D3d11DeviceVscExt for ComPtr<ID3D11Device> {
    /// `ID3D11Device::GetDeviceRemovedReason` (slot 39).
    #[inline]
    fn device_removed_reason(&self) -> i32 {
        com_call!(self.as_raw(), 39, () -> i32)
    }
}

pub(in crate::video::virtual_swapchain) trait D3d12CommandQueueExt {
    fn device(&self) -> Option<ComPtr<ID3D12Device>>;
    fn signal(&self, fence: &ComPtr<ID3D12Fence>, value: u64) -> i32;
}

impl D3d12CommandQueueExt for ComPtr<ID3D12CommandQueue> {
    /// `ID3D12DeviceChild::GetDevice` (slot 7).
    #[inline]
    fn device(&self) -> Option<ComPtr<ID3D12Device>> {
        com_call_ptr_opt!(self.as_raw(), 7, (&ID3D12Device::IID => *const BaseGuid))
    }

    /// `ID3D12CommandQueue::Signal` (slot 14).
    #[inline]
    fn signal(&self, fence: &ComPtr<ID3D12Fence>, value: u64) -> i32 {
        com_call!(self.as_raw(), 14, (fence.as_raw() => usize, value => u64) -> i32)
    }
}

pub(in crate::video::virtual_swapchain) trait D3d12DeviceVscExt {
    fn create_committed_resource(
        &self,
        heap_props: *const super::super::d3d12_ring::HeapProperties,
        heap_flags: u32,
        desc: &crate::video::d3d12::d3d12_com::ResourceDesc,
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
        heap_props: *const super::super::d3d12_ring::HeapProperties,
        heap_flags: u32,
        desc: &crate::video::d3d12::d3d12_com::ResourceDesc,
        initial_state: u32,
    ) -> Result<ComPtr<ID3D12Resource>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            27,
            (
                heap_props => *const super::super::d3d12_ring::HeapProperties,
                heap_flags => u32,
                desc => *const crate::video::d3d12::d3d12_com::ResourceDesc,
                initial_state => u32,
                0 => usize,
                &ID3D12Resource::IID => *const BaseGuid,
            )
        )
    }

    /// `ID3D12Device::CreateSharedHandle` (slot 31).
    #[inline]
    fn create_shared_handle<R: ComInterface>(
        &self,
        obj: &ComPtr<R>,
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
            (initial_value => u64, flags => u32, &ID3D12Fence::IID => *const BaseGuid)
        )
    }

    /// `ID3D12Device::GetDeviceRemovedReason` (slot 37).
    #[inline]
    fn device_removed_reason(&self) -> i32 {
        com_call!(self.as_raw(), 37, () -> i32)
    }
}

pub(in crate::video::virtual_swapchain) trait DxgiFactory1VscExt {
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>>;
}

impl DxgiFactory1VscExt for ComPtr<peerparty_base::com::d3d11::IDXGIFactory1> {
    /// `IDXGIFactory1::EnumAdapters1` (slot 12).
    #[inline]
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>> {
        com_call_ptr_opt!(self.as_raw(), 12, (index => u32))
    }
}

pub(in crate::video::virtual_swapchain) trait DxgiAdapter1Ext {
    fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>>;
}

impl DxgiAdapter1Ext for ComPtr<IDXGIAdapter1> {
    /// `IDXGIAdapter::EnumOutputs` (slot 7).
    #[inline]
    fn enum_outputs(&self, index: u32) -> Option<ComPtr<IDXGIOutput>> {
        com_call_ptr_opt!(self.as_raw(), 7, (index => u32))
    }
}
