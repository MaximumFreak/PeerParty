//! Typed Direct3D 11 COM interface wrappers built on [`crate::com::ComPtr`].

use std::cell::Cell;
use std::ffi::c_void;
use std::marker::PhantomData;

use windows_sys::Win32::Foundation::HANDLE;

// Re-export the core DXGI types previously hosted directly in `d3d11` so existing callers
// keep compiling without churn.
pub use super::dxgi::{AdapterDesc, IDXGIAdapter, IDXGIFactory1, IDXGIResource1};
use super::{ComIid, ComInterface, ComPtr, Guid};

/// `D3D11_TEXTURE2D_DESC` (11 × `u32`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Texture2dDesc {
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub array_size: u32,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access: u32,
    pub misc: u32,
}

/// `D3D11_SUBRESOURCE_DATA`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SubresourceData {
    pub mem: *const c_void,
    pub pitch: u32,
    pub slice_pitch: u32,
}

/// `D3D11_MAPPED_SUBRESOURCE`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MappedSubresource {
    pub data: *mut u8,
    pub row_pitch: u32,
    pub depth_pitch: u32,
}

/// `D3D11_INPUT_ELEMENT_DESC`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InputElementDesc {
    pub semantic_name: *const i8,
    pub semantic_index: u32,
    pub format: u32,
    pub input_slot: u32,
    pub aligned_byte_offset: u32,
    pub input_slot_class: u32,
    pub instance_data_step_rate: u32,
}

// --- Interface marker types ---

pub struct ID3D11Device;
pub struct ID3D11Device1;
pub struct ID3D11Device5;
/// Single-threaded immediate/deferred device context (`Send`, `!Sync`).
pub struct ID3D11DeviceContext(PhantomData<Cell<()>>);
/// Single-threaded `ID3D11DeviceContext4` (`Send`, `!Sync`).
pub struct ID3D11DeviceContext4(PhantomData<Cell<()>>);
pub struct ID3D11Texture2D;
pub struct ID3D11ShaderResourceView;
pub struct ID3D11RenderTargetView;
pub struct ID3D11Buffer;
pub struct ID3D11BlendState;
pub struct ID3D11RasterizerState;
pub struct ID3D11DepthStencilState;
pub struct ID3D11SamplerState;
pub struct ID3D11InputLayout;
pub struct ID3D11VertexShader;
pub struct ID3D11PixelShader;
pub struct ID3D11Fence;
pub struct ID3DBlob;

unsafe impl ComInterface for ID3D11Device {}
unsafe impl ComInterface for ID3D11Device1 {}
unsafe impl ComInterface for ID3D11Device5 {}
unsafe impl ComInterface for ID3D11DeviceContext {}
unsafe impl ComInterface for ID3D11DeviceContext4 {}
unsafe impl ComInterface for ID3D11Texture2D {}
unsafe impl ComInterface for ID3D11ShaderResourceView {}
unsafe impl ComInterface for ID3D11RenderTargetView {}
unsafe impl ComInterface for ID3D11Buffer {}
unsafe impl ComInterface for ID3D11BlendState {}
unsafe impl ComInterface for ID3D11RasterizerState {}
unsafe impl ComInterface for ID3D11DepthStencilState {}
unsafe impl ComInterface for ID3D11SamplerState {}
unsafe impl ComInterface for ID3D11InputLayout {}
unsafe impl ComInterface for ID3D11VertexShader {}
unsafe impl ComInterface for ID3D11PixelShader {}
unsafe impl ComInterface for ID3D11Fence {}
unsafe impl ComInterface for ID3DBlob {}

unsafe impl ComIid for ID3D11Device1 {
    const IID: Guid = Guid(
        0xa04bfb29,
        0x08ef,
        0x43d6,
        [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86],
    );
}

unsafe impl ComIid for ID3D11Device5 {
    const IID: Guid = Guid(
        0x8ffde202,
        0xa0e7,
        0x45df,
        [0x9e, 0x01, 0xe8, 0x37, 0x80, 0x1b, 0x5e, 0xa0],
    );
}

unsafe impl ComIid for ID3D11DeviceContext4 {
    const IID: Guid = Guid(
        0x917600da,
        0xf58c,
        0x4c33,
        [0x98, 0xd8, 0x3e, 0x15, 0xb3, 0x90, 0xfa, 0x24],
    );
}

unsafe impl ComIid for ID3D11Texture2D {
    const IID: Guid = Guid(
        0x6f15aaf2,
        0xd208,
        0x4e89,
        [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
    );
}

unsafe impl ComIid for ID3D11Fence {
    const IID: Guid = Guid(
        0xaffde9d1,
        0x1df7,
        0x4bb7,
        [0x8a, 0x34, 0x0f, 0x46, 0x25, 0x1d, 0xab, 0x80],
    );
}

// --- ID3DBlob ---

impl ComPtr<ID3DBlob> {
    /// `ID3DBlob::GetBufferPointer` (slot 3) + `ID3DBlob::GetBufferSize` (slot 4).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        unsafe {
            let get_ptr: unsafe extern "system" fn(usize) -> *const u8 =
                std::mem::transmute(self.vtable_slot(3));
            let get_len: unsafe extern "system" fn(usize) -> usize =
                std::mem::transmute(self.vtable_slot(4));
            let p = get_ptr(self.as_raw());
            let n = get_len(self.as_raw());
            if p.is_null() || n == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(p, n)
            }
        }
    }
}

// --- ID3D11Device ---

impl ComPtr<ID3D11Device> {
    /// `ID3D11Device::CreateBuffer` (slot 3).
    #[inline]
    pub fn create_buffer(&self, desc: &[u32; 6]) -> Result<ComPtr<ID3D11Buffer>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(3));
            f(self.as_raw(), desc.as_ptr(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateTexture2D` (slot 5).
    #[inline]
    pub fn create_texture_2d(
        &self,
        desc: &Texture2dDesc,
        initial_data: Option<(&[u8], u32)>,
    ) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        let sub = initial_data.map(|(bytes, pitch)| SubresourceData {
            mem: bytes.as_ptr().cast(),
            pitch,
            slice_pitch: 0,
        });
        let init_ptr = sub
            .as_ref()
            .map_or(std::ptr::null(), |s| s as *const SubresourceData);
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                *const Texture2dDesc,
                *const SubresourceData,
                *mut usize,
            ) -> i32 = std::mem::transmute(self.vtable_slot(5));
            f(self.as_raw(), desc, init_ptr, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateShaderResourceView` (slot 7) with a null descriptor.
    #[inline]
    pub fn create_shader_resource_view(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
    ) -> Result<ComPtr<ID3D11ShaderResourceView>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), resource.as_raw(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateRenderTargetView` (slot 9) with a null descriptor.
    #[inline]
    pub fn create_render_target_view(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
    ) -> Result<ComPtr<ID3D11RenderTargetView>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(9));
            f(self.as_raw(), resource.as_raw(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateInputLayout` (slot 11).
    #[inline]
    pub fn create_input_layout(
        &self,
        elements: &[InputElementDesc],
        vs_bytecode: &[u8],
    ) -> Result<ComPtr<ID3D11InputLayout>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                *const InputElementDesc,
                u32,
                *const u8,
                usize,
                *mut usize,
            ) -> i32 = std::mem::transmute(self.vtable_slot(11));
            f(
                self.as_raw(),
                elements.as_ptr(),
                elements.len() as u32,
                vs_bytecode.as_ptr(),
                vs_bytecode.len(),
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateVertexShader` (slot 12).
    #[inline]
    pub fn create_vertex_shader(&self, bytecode: &[u8]) -> Result<ComPtr<ID3D11VertexShader>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u8, usize, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(12));
            f(
                self.as_raw(),
                bytecode.as_ptr(),
                bytecode.len(),
                0,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreatePixelShader` (slot 15).
    #[inline]
    pub fn create_pixel_shader(&self, bytecode: &[u8]) -> Result<ComPtr<ID3D11PixelShader>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u8, usize, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(15));
            f(
                self.as_raw(),
                bytecode.as_ptr(),
                bytecode.len(),
                0,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateBlendState` (slot 20).
    #[inline]
    pub fn create_blend_state(
        &self,
        desc: &[u32; 2 + 8 * 8],
    ) -> Result<ComPtr<ID3D11BlendState>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(20));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateDepthStencilState` (slot 21).
    #[inline]
    pub fn create_depth_stencil_state(
        &self,
        desc: &[u32; 13],
    ) -> Result<ComPtr<ID3D11DepthStencilState>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(21));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateRasterizerState` (slot 22).
    #[inline]
    pub fn create_rasterizer_state(
        &self,
        desc: &[u32; 10],
    ) -> Result<ComPtr<ID3D11RasterizerState>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(22));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateSamplerState` (slot 23).
    #[inline]
    pub fn create_sampler_state(
        &self,
        desc: &[u32; 13],
    ) -> Result<ComPtr<ID3D11SamplerState>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(23));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::GetDeviceRemovedReason` (slot 39).
    #[inline]
    pub fn get_device_removed_reason(&self) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(self.vtable_slot(39));
            f(self.as_raw())
        }
    }

    /// `ID3D11Device::GetImmediateContext` (slot 40).
    #[inline]
    pub fn immediate_context(&self) -> Option<ComPtr<ID3D11DeviceContext>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize) -> () =
                std::mem::transmute(self.vtable_slot(40));
            f(self.as_raw(), &mut out);
            ComPtr::from_raw(out)
        }
    }
}

/// Extension methods on [`ComPtr<ID3D11Device>`] kept as an opt-in trait so crates with
/// their own `create_shader_resource_view_with_desc` extension traits are not shadowed.
pub trait ID3D11DeviceExt {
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
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), resource.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

// --- ID3D11Device1 ---

impl ComPtr<ID3D11Device1> {
    /// `ID3D11Device1::OpenSharedResource1` (slot 48) for `ID3D11Texture2D`.
    #[inline]
    #[expect(clippy::not_unsafe_ptr_arg_deref, reason = "opaque Win32 HANDLE")]
    pub fn open_shared_resource1(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(48));
            f(self.as_raw(), handle, &ID3D11Texture2D::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

// --- ID3D11Device5 ---

impl ComPtr<ID3D11Device5> {
    /// `ID3D11Device5::CreateFence` (slot 68).
    #[inline]
    pub fn create_fence(&self, initial_value: u64, flags: u32) -> Result<ComPtr<ID3D11Fence>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u64, u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(68));
            f(
                self.as_raw(),
                initial_value,
                flags,
                &ID3D11Fence::IID,
                &mut out,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

/// Extension methods on [`ComPtr<ID3D11Device5>`] kept as an opt-in trait so crates with
/// their own `open_shared_fence` extension traits are not shadowed.
pub trait ID3D11Device5Ext {
    /// `ID3D11Device5::OpenSharedFence` (slot 67).
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32>;
}

impl ID3D11Device5Ext for ComPtr<ID3D11Device5> {
    #[inline]
    #[expect(clippy::not_unsafe_ptr_arg_deref, reason = "opaque Win32 HANDLE")]
    fn open_shared_fence(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Fence>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(67));
            f(self.as_raw(), handle, &ID3D11Fence::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

// --- ID3D11Fence ---

impl ComPtr<ID3D11Fence> {
    /// `ID3D11Fence::CreateSharedHandle` (slot 7).
    #[inline]
    pub fn create_shared_handle(&self, access: u32) -> Result<*mut c_void, i32> {
        let mut handle: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32, usize, *mut *mut c_void) -> i32 =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), 0, access, 0, &mut handle)
        };
        if hr < 0 || handle.is_null() {
            return Err(hr);
        }
        Ok(handle)
    }

    /// `ID3D11Fence::GetCompletedValue` (slot 8).
    #[inline]
    pub fn completed_value(&self) -> u64 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> u64 =
                std::mem::transmute(self.vtable_slot(8));
            f(self.as_raw())
        }
    }
}

/// Extension methods on [`ComPtr<ID3D11Fence>`] kept as an opt-in trait so crates with
/// their own fence extension traits are not shadowed.
pub trait ID3D11FenceExt {
    /// `ID3D11Fence::SetEventOnCompletion` (slot 9).
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32;
}

impl ID3D11FenceExt for ComPtr<ID3D11Fence> {
    #[inline]
    #[expect(clippy::not_unsafe_ptr_arg_deref, reason = "opaque Win32 HANDLE")]
    fn set_event_on_completion(&self, value: u64, event: HANDLE) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u64, HANDLE) -> i32 =
                std::mem::transmute(self.vtable_slot(9));
            f(self.as_raw(), value, event)
        }
    }
}

// --- ID3D11Texture2D ---

impl ComPtr<ID3D11Texture2D> {
    /// `ID3D11Texture2D::GetDesc` (slot 10).
    #[inline]
    pub fn desc(&self) -> Texture2dDesc {
        let mut d = Texture2dDesc::default();
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut Texture2dDesc) -> () =
                std::mem::transmute(self.vtable_slot(10));
            f(self.as_raw(), &mut d);
        }
        d
    }
}

// --- ID3D11DeviceContext ---

impl ComPtr<ID3D11DeviceContext> {
    /// `ID3D11DeviceContext::VSSetConstantBuffers` (slot 7) for a single slot.
    #[inline]
    pub fn vs_set_constant_buffer(&self, slot: u32, buffer: &ComPtr<ID3D11Buffer>) {
        let raw = buffer.as_raw();
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *const usize) -> () =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), slot, 1, &raw);
        }
    }

    /// `ID3D11DeviceContext::PSSetShaderResources` (slot 8) for a single slot (`None` unbinds).
    #[inline]
    pub fn ps_set_shader_resource(
        &self,
        slot: u32,
        srv: Option<&ComPtr<ID3D11ShaderResourceView>>,
    ) {
        let raw = srv.map_or(0, ComPtr::as_raw);
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *const usize) -> () =
                std::mem::transmute(self.vtable_slot(8));
            f(self.as_raw(), slot, 1, &raw);
        }
    }

    /// `ID3D11DeviceContext::PSSetShader` (slot 9).
    #[inline]
    pub fn ps_set_shader(&self, shader: &ComPtr<ID3D11PixelShader>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(9));
            f(self.as_raw(), shader.as_raw(), 0, 0);
        }
    }

    /// `ID3D11DeviceContext::PSSetSamplers` (slot 10) for a single slot.
    #[inline]
    pub fn ps_set_sampler(&self, slot: u32, sampler: Option<&ComPtr<ID3D11SamplerState>>) {
        let raw = sampler.map_or(0, ComPtr::as_raw);
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *const usize) -> () =
                std::mem::transmute(self.vtable_slot(10));
            f(self.as_raw(), slot, 1, &raw);
        }
    }

    /// `ID3D11DeviceContext::VSSetShader` (slot 11).
    #[inline]
    pub fn vs_set_shader(&self, shader: &ComPtr<ID3D11VertexShader>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(11));
            f(self.as_raw(), shader.as_raw(), 0, 0);
        }
    }

    /// `ID3D11DeviceContext::DrawIndexed` (slot 12).
    #[inline]
    pub fn draw_indexed(&self, index_count: u32, start_index: u32, base_vertex: i32) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, i32) -> () =
                std::mem::transmute(self.vtable_slot(12));
            f(self.as_raw(), index_count, start_index, base_vertex);
        }
    }

    /// `ID3D11DeviceContext::Map` (slot 14).
    #[inline]
    pub fn map<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
        subresource: u32,
        map_type: u32,
        map_flags: u32,
    ) -> Result<MappedSubresource, i32> {
        let mut mapped = MappedSubresource {
            data: std::ptr::null_mut(),
            row_pitch: 0,
            depth_pitch: 0,
        };
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                usize,
                u32,
                u32,
                u32,
                *mut MappedSubresource,
            ) -> i32 = std::mem::transmute(self.vtable_slot(14));
            f(
                self.as_raw(),
                resource.as_raw(),
                subresource,
                map_type,
                map_flags,
                &mut mapped,
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        Ok(mapped)
    }

    /// `ID3D11DeviceContext::Unmap` (slot 15).
    #[inline]
    pub fn unmap<R: ComInterface>(&self, resource: &ComPtr<R>, subresource: u32) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(15));
            f(self.as_raw(), resource.as_raw(), subresource);
        }
    }

    /// `ID3D11DeviceContext::PSSetConstantBuffers` (slot 16) for a single slot.
    #[inline]
    pub fn ps_set_constant_buffer(&self, slot: u32, buffer: &ComPtr<ID3D11Buffer>) {
        let raw = buffer.as_raw();
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *const usize) -> () =
                std::mem::transmute(self.vtable_slot(16));
            f(self.as_raw(), slot, 1, &raw);
        }
    }

    /// `ID3D11DeviceContext::IASetInputLayout` (slot 17).
    #[inline]
    pub fn ia_set_input_layout(&self, layout: &ComPtr<ID3D11InputLayout>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(17));
            f(self.as_raw(), layout.as_raw());
        }
    }

    /// `ID3D11DeviceContext::IASetInputLayout(NULL)` (slot 17).
    #[inline]
    pub fn ia_clear_input_layout(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(17));
            f(self.as_raw(), 0);
        }
    }

    /// `ID3D11DeviceContext::IASetVertexBuffers` (slot 18) for a single slot.
    #[inline]
    pub fn ia_set_vertex_buffer(
        &self,
        slot: u32,
        buffer: &ComPtr<ID3D11Buffer>,
        stride: u32,
        offset: u32,
    ) {
        let raw = buffer.as_raw();
        unsafe {
            let f: unsafe extern "system" fn(
                usize,
                u32,
                u32,
                *const usize,
                *const u32,
                *const u32,
            ) -> () = std::mem::transmute(self.vtable_slot(18));
            f(self.as_raw(), slot, 1, &raw, &stride, &offset);
        }
    }

    /// `ID3D11DeviceContext::IASetIndexBuffer` (slot 19).
    #[inline]
    pub fn ia_set_index_buffer(&self, buffer: &ComPtr<ID3D11Buffer>, format: u32, offset: u32) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32, u32) -> () =
                std::mem::transmute(self.vtable_slot(19));
            f(self.as_raw(), buffer.as_raw(), format, offset);
        }
    }

    /// `ID3D11DeviceContext::GSSetShader(NULL, NULL, 0)` (slot 23).
    #[inline]
    pub fn gs_clear_shader(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(23));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    /// `ID3D11DeviceContext::IASetPrimitiveTopology` (slot 24).
    #[inline]
    pub fn ia_set_primitive_topology(&self, topology: u32) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(24));
            f(self.as_raw(), topology);
        }
    }

    /// `ID3D11DeviceContext::OMSetRenderTargets` (slot 33) for a single RTV and no DSV.
    #[inline]
    pub fn om_set_render_target(&self, rtv: &ComPtr<ID3D11RenderTargetView>) {
        let raw = rtv.as_raw();
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(33));
            f(self.as_raw(), 1, &raw, 0);
        }
    }

    /// `ID3D11DeviceContext::OMSetBlendState` (slot 35).
    #[inline]
    pub fn om_set_blend_state(
        &self,
        blend: Option<&ComPtr<ID3D11BlendState>>,
        blend_factor: &[f32; 4],
        sample_mask: u32,
    ) {
        let raw = blend.map_or(0, ComPtr::as_raw);
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const f32, u32) -> () =
                std::mem::transmute(self.vtable_slot(35));
            f(self.as_raw(), raw, blend_factor.as_ptr(), sample_mask);
        }
    }

    /// `ID3D11DeviceContext::OMSetDepthStencilState` (slot 36).
    #[inline]
    pub fn om_set_depth_stencil_state(
        &self,
        depth: Option<&ComPtr<ID3D11DepthStencilState>>,
        stencil_ref: u32,
    ) {
        let raw = depth.map_or(0, ComPtr::as_raw);
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(36));
            f(self.as_raw(), raw, stencil_ref);
        }
    }

    /// `ID3D11DeviceContext::RSSetState` (slot 43).
    #[inline]
    pub fn rs_set_state(&self, rasterizer: Option<&ComPtr<ID3D11RasterizerState>>) {
        let raw = rasterizer.map_or(0, ComPtr::as_raw);
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(43));
            f(self.as_raw(), raw);
        }
    }

    /// `ID3D11DeviceContext::RSSetViewports` (slot 44) for a single viewport.
    #[inline]
    pub fn rs_set_viewport(&self, viewport: &[f32; 6]) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const [f32; 6]) -> () =
                std::mem::transmute(self.vtable_slot(44));
            f(self.as_raw(), 1, viewport);
        }
    }

    /// `ID3D11DeviceContext::RSSetScissorRects` (slot 45) for 0 or 1 scissor rect.
    #[inline]
    pub fn rs_set_scissor_rect(&self, rect: Option<&[i32; 4]>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const [i32; 4]) -> () =
                std::mem::transmute(self.vtable_slot(45));
            match rect {
                Some(r) => f(self.as_raw(), 1, r),
                None => f(self.as_raw(), 0, std::ptr::null()),
            }
        }
    }

    /// `ID3D11DeviceContext::CopyResource` (slot 47).
    #[inline]
    pub fn copy_resource<R1: ComInterface, R2: ComInterface>(
        &self,
        dst: &ComPtr<R1>,
        src: &ComPtr<R2>,
    ) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(47));
            f(self.as_raw(), dst.as_raw(), src.as_raw());
        }
    }

    /// `ID3D11DeviceContext::CopyResource` (slot 47) with a raw source resource pointer.
    ///
    /// # Safety
    /// `src` must be a valid `ID3D11Resource` pointer belonging to the same device.
    #[inline]
    pub unsafe fn copy_resource_from_raw<R: ComInterface>(&self, dst: &ComPtr<R>, src: usize) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(47));
            f(self.as_raw(), dst.as_raw(), src);
        }
    }

    /// `ID3D11DeviceContext::UpdateSubresource` (slot 48) with a null `pDstBox`.
    ///
    /// # Safety
    /// `src_data` must point to a valid buffer of at least the size required by `dst`
    /// and `src_row_pitch` / `src_depth_pitch`.
    #[inline]
    pub unsafe fn update_subresource<R: ComInterface>(
        &self,
        dst: &ComPtr<R>,
        dst_subresource: u32,
        src_data: *const c_void,
        src_row_pitch: u32,
        src_depth_pitch: u32,
    ) {
        unsafe {
            let f: unsafe extern "system" fn(
                usize,
                usize,
                u32,
                usize,
                *const c_void,
                u32,
                u32,
            ) -> () = std::mem::transmute(self.vtable_slot(48));
            f(
                self.as_raw(),
                dst.as_raw(),
                dst_subresource,
                0,
                src_data,
                src_row_pitch,
                src_depth_pitch,
            );
        }
    }

    /// `ID3D11DeviceContext::ClearRenderTargetView` (slot 50).
    #[inline]
    pub fn clear_render_target_view(&self, rtv: &ComPtr<ID3D11RenderTargetView>, color: &[f32; 4]) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const f32) -> () =
                std::mem::transmute(self.vtable_slot(50));
            f(self.as_raw(), rtv.as_raw(), color.as_ptr());
        }
    }

    /// `ID3D11DeviceContext::ResolveSubresource` (slot 57).
    #[inline]
    pub fn resolve_subresource(
        &self,
        dst: &ComPtr<ID3D11Texture2D>,
        dst_subresource: u32,
        src: &ComPtr<ID3D11Texture2D>,
        src_subresource: u32,
        format: u32,
    ) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32, usize, u32, u32) -> () =
                std::mem::transmute(self.vtable_slot(57));
            f(
                self.as_raw(),
                dst.as_raw(),
                dst_subresource,
                src.as_raw(),
                src_subresource,
                format,
            );
        }
    }

    /// `ID3D11DeviceContext::HSSetShader(NULL, NULL, 0)` (slot 60).
    #[inline]
    pub fn hs_clear_shader(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(60));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    /// `ID3D11DeviceContext::DSSetShader(NULL, NULL, 0)` (slot 64).
    #[inline]
    pub fn ds_clear_shader(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(64));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    /// `ID3D11DeviceContext::Flush` (slot 111).
    #[inline]
    pub fn flush(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> () =
                std::mem::transmute(self.vtable_slot(111));
            f(self.as_raw());
        }
    }
}

/// Extension methods on [`ComPtr<ID3D11DeviceContext>`] kept as an opt-in trait so crates
/// with their own context extension traits are not shadowed.
pub trait ID3D11DeviceContextExt {
    /// `ID3D11DeviceContext::Draw` (slot 13).
    fn draw(&self, vertex_count: u32, start_vertex_location: u32);
    /// `ID3D11DeviceContext::ClearState` (slot 110).
    fn clear_state(&self);
}

impl ID3D11DeviceContextExt for ComPtr<ID3D11DeviceContext> {
    #[inline]
    fn draw(&self, vertex_count: u32, start_vertex_location: u32) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32) -> () =
                std::mem::transmute(self.vtable_slot(13));
            f(self.as_raw(), vertex_count, start_vertex_location);
        }
    }

    #[inline]
    fn clear_state(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> () =
                std::mem::transmute(self.vtable_slot(110));
            f(self.as_raw());
        }
    }
}

// --- ID3D11DeviceContext4 ---

impl ComPtr<ID3D11DeviceContext4> {
    /// `ID3D11DeviceContext4::Signal` (slot 147).
    #[inline]
    pub fn signal(&self, fence: &ComPtr<ID3D11Fence>, value: u64) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u64) -> i32 =
                std::mem::transmute(self.vtable_slot(147));
            f(self.as_raw(), fence.as_raw(), value)
        }
    }

    /// `ID3D11DeviceContext4::Wait` (slot 148).
    #[inline]
    pub fn wait(&self, fence: &ComPtr<ID3D11Fence>, value: u64) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u64) -> i32 =
                std::mem::transmute(self.vtable_slot(148));
            f(self.as_raw(), fence.as_raw(), value)
        }
    }
}
