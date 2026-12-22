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
    /// Texture width in texels.
    pub width: u32,
    /// Texture height in texels.
    pub height: u32,
    /// Maximum number of mipmap levels.
    pub mip_levels: u32,
    /// Number of textures in the texture array.
    pub array_size: u32,
    /// `DXGI_FORMAT` value.
    pub format: u32,
    /// Multisample count per pixel.
    pub sample_count: u32,
    /// Multisample quality level.
    pub sample_quality: u32,
    /// `D3D11_USAGE` value.
    pub usage: u32,
    /// `D3D11_BIND_FLAG` bitmask.
    pub bind_flags: u32,
    /// `D3D11_CPU_ACCESS_FLAG` bitmask.
    pub cpu_access: u32,
    /// `D3D11_RESOURCE_MISC_FLAG` bitmask.
    pub misc: u32,
}

/// `D3D11_SUBRESOURCE_DATA`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SubresourceData {
    /// Pointer to initialization data.
    pub mem: *const c_void,
    /// Byte distance between consecutive rows.
    pub pitch: u32,
    /// Byte distance between consecutive depth slices.
    pub slice_pitch: u32,
}

/// `D3D11_MAPPED_SUBRESOURCE`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MappedSubresource {
    /// Pointer to mapped subresource memory.
    pub data: *mut u8,
    /// Row pitch in bytes.
    pub row_pitch: u32,
    /// Depth pitch in bytes.
    pub depth_pitch: u32,
}

/// `D3D11_INPUT_ELEMENT_DESC`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InputElementDesc {
    /// HLSL semantic name (null-terminated C string).
    pub semantic_name: *const i8,
    /// Semantic index for elements sharing a name.
    pub semantic_index: u32,
    /// `DXGI_FORMAT` value.
    pub format: u32,
    /// Input-assembler slot index.
    pub input_slot: u32,
    /// Byte offset from the start of the vertex.
    pub aligned_byte_offset: u32,
    /// `D3D11_INPUT_CLASSIFICATION` value.
    pub input_slot_class: u32,
    /// Instances to draw using the same per-instance data before advancing.
    pub instance_data_step_rate: u32,
}

// --- Interface marker types ---

/// `ID3D11Device` COM interface marker.
pub struct ID3D11Device;
/// `ID3D11Device1` COM interface marker.
pub struct ID3D11Device1;
/// `ID3D11Device5` COM interface marker.
pub struct ID3D11Device5;
/// Single-threaded immediate/deferred device context (`Send`, `!Sync`).
pub struct ID3D11DeviceContext(PhantomData<Cell<()>>);
/// Single-threaded `ID3D11DeviceContext4` (`Send`, `!Sync`).
pub struct ID3D11DeviceContext4(PhantomData<Cell<()>>);
/// `ID3D11Texture2D` COM interface marker.
pub struct ID3D11Texture2D;
/// `ID3D11ShaderResourceView` COM interface marker.
pub struct ID3D11ShaderResourceView;
/// `ID3D11RenderTargetView` COM interface marker.
pub struct ID3D11RenderTargetView;
/// `ID3D11Buffer` COM interface marker.
pub struct ID3D11Buffer;
/// `ID3D11BlendState` COM interface marker.
pub struct ID3D11BlendState;
/// `ID3D11RasterizerState` COM interface marker.
pub struct ID3D11RasterizerState;
/// `ID3D11DepthStencilState` COM interface marker.
pub struct ID3D11DepthStencilState;
/// `ID3D11SamplerState` COM interface marker.
pub struct ID3D11SamplerState;
/// `ID3D11InputLayout` COM interface marker.
pub struct ID3D11InputLayout;
/// `ID3D11VertexShader` COM interface marker.
pub struct ID3D11VertexShader;
/// `ID3D11PixelShader` COM interface marker.
pub struct ID3D11PixelShader;
/// `ID3D11Fence` COM interface marker.
pub struct ID3D11Fence;
/// `ID3DBlob` COM interface marker.
pub struct ID3DBlob;

// SAFETY: `ID3D11Device` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Device {}
// SAFETY: `ID3D11Device1` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Device1 {}
// SAFETY: `ID3D11Device5` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Device5 {}
// SAFETY: `ID3D11DeviceContext` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11DeviceContext {}
// SAFETY: `ID3D11DeviceContext4` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11DeviceContext4 {}
// SAFETY: `ID3D11Texture2D` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Texture2D {}
// SAFETY: `ID3D11ShaderResourceView` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11ShaderResourceView {}
// SAFETY: `ID3D11RenderTargetView` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11RenderTargetView {}
// SAFETY: `ID3D11Buffer` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Buffer {}
// SAFETY: `ID3D11BlendState` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11BlendState {}
// SAFETY: `ID3D11RasterizerState` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11RasterizerState {}
// SAFETY: `ID3D11DepthStencilState` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11DepthStencilState {}
// SAFETY: `ID3D11SamplerState` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11SamplerState {}
// SAFETY: `ID3D11InputLayout` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11InputLayout {}
// SAFETY: `ID3D11VertexShader` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11VertexShader {}
// SAFETY: `ID3D11PixelShader` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11PixelShader {}
// SAFETY: `ID3D11Fence` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Fence {}
// SAFETY: `ID3DBlob` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3DBlob {}

// SAFETY: Matches the documented Windows COM IID for `ID3D11Device1`.
unsafe impl ComIid for ID3D11Device1 {
    const IID: Guid = Guid(
        0xa04bfb29,
        0x08ef,
        0x43d6,
        [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86],
    );
}

// SAFETY: Matches the documented Windows COM IID for `ID3D11Device5`.
unsafe impl ComIid for ID3D11Device5 {
    const IID: Guid = Guid(
        0x8ffde202,
        0xa0e7,
        0x45df,
        [0x9e, 0x01, 0xe8, 0x37, 0x80, 0x1b, 0x5e, 0xa0],
    );
}

// SAFETY: Matches the documented Windows COM IID for `ID3D11DeviceContext4`.
unsafe impl ComIid for ID3D11DeviceContext4 {
    const IID: Guid = Guid(
        0x917600da,
        0xf58c,
        0x4c33,
        [0x98, 0xd8, 0x3e, 0x15, 0xb3, 0x90, 0xfa, 0x24],
    );
}

// SAFETY: Matches the documented Windows COM IID for `ID3D11Texture2D`.
unsafe impl ComIid for ID3D11Texture2D {
    const IID: Guid = Guid(
        0x6f15aaf2,
        0xd208,
        0x4e89,
        [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
    );
}

// SAFETY: Matches the documented Windows COM IID for `ID3D11Fence`.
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
        // SAFETY: `self.ptr` is a valid `ID3DBlob` whose slots 3 and 4 return a live `(ptr, len)` buffer slice tied to `&self` (empty slice if null or zero-length).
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
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 3 is `CreateBuffer`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(3));
            f(self.as_raw(), desc.as_ptr(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateBuffer` writes an owned COM pointer to `out`.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 5 is `CreateTexture2D`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: On success, `ID3D11Device::CreateTexture2D` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateShaderResourceView` (slot 7) with a null descriptor.
    #[inline]
    pub fn create_shader_resource_view(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
    ) -> Result<ComPtr<ID3D11ShaderResourceView>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 7 is `CreateShaderResourceView`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), resource.as_raw(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateShaderResourceView` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateRenderTargetView` (slot 9) with a null descriptor.
    #[inline]
    pub fn create_render_target_view(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
    ) -> Result<ComPtr<ID3D11RenderTargetView>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 9 is `CreateRenderTargetView`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(9));
            f(self.as_raw(), resource.as_raw(), 0, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateRenderTargetView` writes an owned COM pointer to `out`.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 11 is `CreateInputLayout`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: On success, `ID3D11Device::CreateInputLayout` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateVertexShader` (slot 12).
    #[inline]
    pub fn create_vertex_shader(&self, bytecode: &[u8]) -> Result<ComPtr<ID3D11VertexShader>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 12 is `CreateVertexShader`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: On success, `ID3D11Device::CreateVertexShader` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreatePixelShader` (slot 15).
    #[inline]
    pub fn create_pixel_shader(&self, bytecode: &[u8]) -> Result<ComPtr<ID3D11PixelShader>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 15 is `CreatePixelShader`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: On success, `ID3D11Device::CreatePixelShader` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateBlendState` (slot 20).
    #[inline]
    pub fn create_blend_state(
        &self,
        desc: &[u32; 2 + 8 * 8],
    ) -> Result<ComPtr<ID3D11BlendState>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 20 is `CreateBlendState`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(20));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateBlendState` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateDepthStencilState` (slot 21).
    #[inline]
    pub fn create_depth_stencil_state(
        &self,
        desc: &[u32; 13],
    ) -> Result<ComPtr<ID3D11DepthStencilState>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 21 is `CreateDepthStencilState`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(21));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateDepthStencilState` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateRasterizerState` (slot 22).
    #[inline]
    pub fn create_rasterizer_state(
        &self,
        desc: &[u32; 10],
    ) -> Result<ComPtr<ID3D11RasterizerState>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 22 is `CreateRasterizerState`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(22));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateRasterizerState` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateSamplerState` (slot 23).
    #[inline]
    pub fn create_sampler_state(
        &self,
        desc: &[u32; 13],
    ) -> Result<ComPtr<ID3D11SamplerState>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 23 is `CreateSamplerState`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(23));
            f(self.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateSamplerState` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::GetDeviceRemovedReason` (slot 39).
    #[inline]
    pub fn get_device_removed_reason(&self) -> i32 {
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 39 is `GetDeviceRemovedReason`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 40 is `GetImmediateContext`, which writes an owned `ID3D11DeviceContext` pointer to `out`.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Device` whose vtable slot 7 is `CreateShaderResourceView`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), resource.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device::CreateShaderResourceView` writes an owned COM pointer to `out`.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Device1` whose vtable slot 48 is `OpenSharedResource1`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(48));
            f(self.as_raw(), handle, &ID3D11Texture2D::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device1::OpenSharedResource1` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

// --- ID3D11Device5 ---

impl ComPtr<ID3D11Device5> {
    /// `ID3D11Device5::CreateFence` (slot 68).
    #[inline]
    pub fn create_fence(&self, initial_value: u64, flags: u32) -> Result<ComPtr<ID3D11Fence>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `ID3D11Device5` whose vtable slot 68 is `CreateFence`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: On success, `ID3D11Device5::CreateFence` writes an owned COM pointer to `out`.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Device5` whose vtable slot 67 is `OpenSharedFence`, and all borrowed arguments/out-pointers stay valid for the call.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HANDLE, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(67));
            f(self.as_raw(), handle, &ID3D11Fence::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success, `ID3D11Device5::OpenSharedFence` writes an owned COM pointer to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

// --- ID3D11Fence ---

impl ComPtr<ID3D11Fence> {
    /// `ID3D11Fence::CreateSharedHandle` (slot 7).
    #[inline]
    pub fn create_shared_handle(&self, access: u32) -> Result<*mut c_void, i32> {
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: `self.ptr` is a valid `ID3D11Fence` whose vtable slot 7 is `CreateSharedHandle`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Fence` whose vtable slot 8 is `GetCompletedValue`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Fence` whose vtable slot 9 is `SetEventOnCompletion`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11Texture2D` whose vtable slot 10 is `GetDesc`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut Texture2dDesc) -> () =
                std::mem::transmute(self.vtable_slot(10));
            f(self.as_raw(), &mut d);
        }
        d
    }
}

mod context;

pub use context::ID3D11DeviceContextExt;
