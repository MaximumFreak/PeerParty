//! Zero-dependency RAII [`ComPtr<T>`], borrowed [`ComRef<'a, T>`], and typed COM interface
//! wrappers for Direct3D 11 and DXGI.
//!
//! The core smart-pointer layer (`ComPtr`, `ComRef`, `ComInterface`, `ComIid`, `Guid`,
//! `IUnknown`) is platform-neutral so mock-vtable unit tests run on both Windows and Linux.
//! The Direct3D 11 and DXGI interface wrappers are compiled on Windows (`#[cfg(windows)]`).

use std::ffi::c_void;
use std::fmt;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::ptr::NonNull;

/// A COM GUID, laid out as Windows' `(Data1, Data2, Data3, Data4)`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

/// Marker trait for a COM interface whose vtable starts with `IUnknown`
/// (`QueryInterface` = slot 0, `AddRef` = slot 1, `Release` = slot 2).
///
/// # Safety
/// Implementors must only represent valid COM interfaces inheriting from `IUnknown`.
pub unsafe trait ComInterface {}

/// A COM interface with a known interface identifier (`IID`) for [`ComPtr::query`].
///
/// # Safety
/// `IID` must be the exact Windows interface identifier for `Self`.
pub unsafe trait ComIid: ComInterface {
    const IID: Guid;
}

/// Base `IUnknown` COM interface marker.
pub struct IUnknown;

unsafe impl ComInterface for IUnknown {}
unsafe impl ComIid for IUnknown {
    const IID: Guid = Guid(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
}

/// Owning RAII smart pointer to a COM interface (`IUnknown`-derived).
///
/// Guaranteed to be non-null and `#[repr(transparent)]` over [`NonNull<c_void>`], so
/// `Option<ComPtr<T>>` has the exact size and ABI of a raw pointer / `usize`.
/// Calls `IUnknown::AddRef` (slot 1) on [`Clone`] and `IUnknown::Release` (slot 2) on [`Drop`].
#[repr(transparent)]
pub struct ComPtr<T: ComInterface> {
    ptr: NonNull<c_void>,
    _marker: PhantomData<*const T>,
}

// Thread-safety mirrors the underlying interface marker `T`:
// e.g. `ID3D11Device` / immutable resources are `Send + Sync`, whereas single-threaded
// `ID3D11DeviceContext` is `Send` but `!Sync`.
unsafe impl<T: ComInterface + Send> Send for ComPtr<T> {}
unsafe impl<T: ComInterface + Sync> Sync for ComPtr<T> {}

impl<T: ComInterface> fmt::Debug for ComPtr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ComPtr({:#x})", self.as_raw())
    }
}

impl<T: ComInterface> PartialEq for ComPtr<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<T: ComInterface> Eq for ComPtr<T> {}

impl<T: ComInterface> ComPtr<T> {
    /// Takes ownership of a raw COM interface pointer without calling `AddRef`.
    /// Returns `None` if `ptr == 0`.
    ///
    /// # Safety
    /// If non-zero, `ptr` must be a valid, owned COM interface pointer of type `T` whose
    /// reference count the caller is transferring to this `ComPtr`.
    #[inline]
    pub unsafe fn from_raw(ptr: usize) -> Option<Self> {
        NonNull::new(ptr as *mut c_void).map(|ptr| Self {
            ptr,
            _marker: PhantomData,
        })
    }

    /// Wraps a borrowed raw COM interface pointer and calls `IUnknown::AddRef` (slot 1).
    /// Returns `None` if `ptr == 0`.
    ///
    /// # Safety
    /// If non-zero, `ptr` must be a valid COM interface pointer of type `T`.
    #[inline]
    pub unsafe fn from_borrowed(ptr: usize) -> Option<Self> {
        let owned = unsafe { Self::from_raw(ptr) }?;
        owned.add_ref();
        Some(owned)
    }

    /// Returns the raw COM interface pointer as `usize` without transferring ownership.
    #[inline]
    pub fn as_raw(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    /// Consumes this `ComPtr` and returns the raw pointer without calling `Release`.
    #[inline]
    pub fn into_raw(self) -> usize {
        let this = ManuallyDrop::new(self);
        this.ptr.as_ptr() as usize
    }

    /// Reads the `slot`-th function pointer from this COM object's vtable.
    #[inline]
    unsafe fn vtable_slot(&self, slot: usize) -> usize {
        let obj = self.ptr.as_ptr() as *const *const usize;
        unsafe { *(*obj).add(slot) }
    }

    /// Calls `IUnknown::AddRef` (vtable slot 1).
    #[inline]
    fn add_ref(&self) -> u32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> u32 =
                std::mem::transmute(self.vtable_slot(1));
            f(self.as_raw())
        }
    }

    /// Calls `IUnknown::QueryInterface` (vtable slot 0) for interface `U`.
    #[inline]
    pub fn query<U: ComIid>(&self) -> Option<ComPtr<U>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(0));
            f(self.as_raw(), &U::IID, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }
}

impl<T: ComInterface> Clone for ComPtr<T> {
    #[inline]
    fn clone(&self) -> Self {
        self.add_ref();
        Self {
            ptr: self.ptr,
            _marker: PhantomData,
        }
    }
}

impl<T: ComInterface> Drop for ComPtr<T> {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> u32 =
                std::mem::transmute(self.vtable_slot(2));
            f(self.as_raw());
        }
    }
}

/// Non-owning borrowed handle to a COM interface (does NOT call `AddRef` or `Release`).
///
/// Dereferences to [`ComPtr<T>`] so all typed `&self` interface methods can be called
/// directly on borrowed handles without reference-count traffic on hot paths.
#[repr(transparent)]
pub struct ComRef<'a, T: ComInterface> {
    inner: ManuallyDrop<ComPtr<T>>,
    _life: PhantomData<&'a T>,
}

impl<'a, T: ComInterface> ComRef<'a, T> {
    /// Borrows a raw COM interface pointer without calling `AddRef` or `Release`.
    /// Returns `None` if `ptr == 0`.
    ///
    /// # Safety
    /// If non-zero, `ptr` must remain a valid COM interface pointer of type `T` for `'a`.
    #[inline]
    pub unsafe fn from_raw(ptr: usize) -> Option<Self> {
        let owned = unsafe { ComPtr::from_raw(ptr) }?;
        Some(Self {
            inner: ManuallyDrop::new(owned),
            _life: PhantomData,
        })
    }

    /// Upgrades this borrowed handle to an owned [`ComPtr<T>`] by calling `AddRef`.
    #[inline]
    pub fn to_owned_ptr(&self) -> ComPtr<T> {
        (**self).clone()
    }
}

impl<T: ComInterface> Deref for ComRef<'_, T> {
    type Target = ComPtr<T>;

    #[inline]
    fn deref(&self) -> &ComPtr<T> {
        &self.inner
    }
}

// ---------------------------------------------------------------------------
// Direct3D 11 & DXGI typed interfaces (Windows only)
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub mod d3d11 {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::marker::PhantomData;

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

    /// `DXGI_ADAPTER_DESC`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct AdapterDesc {
        pub description: [u16; 128],
        pub vendor: u32,
        pub device: u32,
        pub subsys: u32,
        pub revision: u32,
        pub video_memory: usize,
        pub system_memory: usize,
        pub shared_memory: usize,
        pub luid_low: u32,
        pub luid_high: i32,
    }

    // --- Interface marker types ---

    pub struct ID3D11Device;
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
    pub struct IDXGIResource1;
    pub struct IDXGIFactory1;
    pub struct IDXGIAdapter;

    unsafe impl ComInterface for ID3D11Device {}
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
    unsafe impl ComInterface for IDXGIResource1 {}
    unsafe impl ComInterface for IDXGIFactory1 {}
    unsafe impl ComInterface for IDXGIAdapter {}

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

    unsafe impl ComIid for ID3D11Fence {
        const IID: Guid = Guid(
            0xaffde9d1,
            0x1df7,
            0x4bb7,
            [0x8a, 0x34, 0x0f, 0x46, 0x25, 0x1d, 0xab, 0x80],
        );
    }

    unsafe impl ComIid for IDXGIResource1 {
        const IID: Guid = Guid(
            0x30961379,
            0x4609,
            0x4a41,
            [0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1],
        );
    }

    unsafe impl ComIid for IDXGIFactory1 {
        const IID: Guid = Guid(
            0x770aae78,
            0xf26f,
            0x4dba,
            [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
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
        pub fn create_vertex_shader(
            &self,
            bytecode: &[u8],
        ) -> Result<ComPtr<ID3D11VertexShader>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    *const u8,
                    usize,
                    usize,
                    *mut usize,
                ) -> i32 = std::mem::transmute(self.vtable_slot(12));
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
        pub fn create_pixel_shader(
            &self,
            bytecode: &[u8],
        ) -> Result<ComPtr<ID3D11PixelShader>, i32> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    *const u8,
                    usize,
                    usize,
                    *mut usize,
                ) -> i32 = std::mem::transmute(self.vtable_slot(15));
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

    // --- ID3D11Device5 ---

    impl ComPtr<ID3D11Device5> {
        /// `ID3D11Device5::CreateFence` (slot 68).
        #[inline]
        pub fn create_fence(
            &self,
            initial_value: u64,
            flags: u32,
        ) -> Result<ComPtr<ID3D11Fence>, i32> {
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

    // --- ID3D11Fence ---

    impl ComPtr<ID3D11Fence> {
        /// `ID3D11Fence::CreateSharedHandle` (slot 7).
        #[inline]
        pub fn create_shared_handle(&self, access: u32) -> Result<*mut c_void, i32> {
            let mut handle: *mut c_void = std::ptr::null_mut();
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    usize,
                    u32,
                    usize,
                    *mut *mut c_void,
                ) -> i32 = std::mem::transmute(self.vtable_slot(7));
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

    // --- IDXGIResource1 ---

    impl ComPtr<IDXGIResource1> {
        /// `IDXGIResource1::CreateSharedHandle` (slot 13).
        #[inline]
        pub fn create_shared_handle(&self, access: u32) -> Result<*mut c_void, i32> {
            let mut handle: *mut c_void = std::ptr::null_mut();
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    usize,
                    usize,
                    u32,
                    usize,
                    *mut *mut c_void,
                ) -> i32 = std::mem::transmute(self.vtable_slot(13));
                f(self.as_raw(), 0, access, 0, &mut handle)
            };
            if hr < 0 || handle.is_null() {
                return Err(hr);
            }
            Ok(handle)
        }
    }

    // --- IDXGIFactory1 & IDXGIAdapter ---

    impl ComPtr<IDXGIFactory1> {
        /// `IDXGIFactory::EnumAdapters` (slot 7).
        #[inline]
        pub fn enum_adapters(&self, index: u32) -> Option<ComPtr<IDXGIAdapter>> {
            let mut out = 0usize;
            let hr = unsafe {
                let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                    std::mem::transmute(self.vtable_slot(7));
                f(self.as_raw(), index, &mut out)
            };
            if hr < 0 {
                return None;
            }
            unsafe { ComPtr::from_raw(out) }
        }
    }

    impl ComPtr<IDXGIAdapter> {
        /// `IDXGIAdapter::GetDesc` (slot 8).
        #[inline]
        pub fn desc(&self) -> Result<AdapterDesc, i32> {
            let mut d: AdapterDesc = unsafe { std::mem::zeroed() };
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
        pub fn clear_render_target_view(
            &self,
            rtv: &ComPtr<ID3D11RenderTargetView>,
            color: &[f32; 4],
        ) {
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
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::{ComIid, ComInterface, ComPtr, ComRef, Guid, IUnknown};

    #[repr(C)]
    struct MockVtable {
        query_interface: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
        add_ref: unsafe extern "system" fn(usize) -> u32,
        release: unsafe extern "system" fn(usize) -> u32,
    }

    #[repr(C)]
    struct MockObject {
        vtbl: *const MockVtable,
        refs: AtomicU32,
        add_ref_calls: AtomicU32,
        release_calls: AtomicU32,
    }

    const E_NOINTERFACE: i32 = -2147467262; // 0x80004002_u32 as i32

    struct IMockAlt;
    unsafe impl ComInterface for IMockAlt {}
    unsafe impl ComIid for IMockAlt {
        const IID: Guid = Guid(0x12345678, 0x9abc, 0xdef0, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    struct IMockMissing;
    unsafe impl ComInterface for IMockMissing {}
    unsafe impl ComIid for IMockMissing {
        const IID: Guid = Guid(0xdeadbeef, 0x0000, 0x0000, [0; 8]);
    }

    unsafe extern "system" fn mock_qi(this: usize, iid: *const Guid, out: *mut usize) -> i32 {
        let obj = unsafe { &*(this as *const MockObject) };
        let want = unsafe { *iid };
        if want == IUnknown::IID || want == IMockAlt::IID {
            obj.refs.fetch_add(1, Ordering::Relaxed);
            obj.add_ref_calls.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = this };
            0
        } else {
            unsafe { *out = 0 };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn mock_add_ref(this: usize) -> u32 {
        let obj = unsafe { &*(this as *const MockObject) };
        obj.add_ref_calls.fetch_add(1, Ordering::Relaxed);
        obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn mock_release(this: usize) -> u32 {
        let obj = unsafe { &*(this as *const MockObject) };
        obj.release_calls.fetch_add(1, Ordering::Relaxed);
        obj.refs.fetch_sub(1, Ordering::Relaxed) - 1
    }

    static MOCK_VTBL: MockVtable = MockVtable {
        query_interface: mock_qi,
        add_ref: mock_add_ref,
        release: mock_release,
    };

    impl MockObject {
        fn new(initial_refs: u32) -> Box<Self> {
            Box::new(Self {
                vtbl: &MOCK_VTBL,
                refs: AtomicU32::new(initial_refs),
                add_ref_calls: AtomicU32::new(0),
                release_calls: AtomicU32::new(0),
            })
        }

        fn raw(&self) -> usize {
            (self as *const Self) as usize
        }
    }

    #[test]
    fn layout_matches_pointer_with_niche_optimization() {
        assert_eq!(
            std::mem::size_of::<ComPtr<IUnknown>>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<Option<ComPtr<IUnknown>>>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<Option<ComRef<'_, IUnknown>>>(),
            std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn null_pointers_return_none() {
        assert!(unsafe { ComPtr::<IUnknown>::from_raw(0) }.is_none());
        assert!(unsafe { ComPtr::<IUnknown>::from_borrowed(0) }.is_none());
        assert!(unsafe { ComRef::<IUnknown>::from_raw(0) }.is_none());
    }

    #[test]
    fn from_raw_owns_and_releases_on_drop() {
        let obj = MockObject::new(1);
        {
            let p = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
            assert_eq!(p.as_raw(), obj.raw());
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 0);
            assert_eq!(obj.release_calls.load(Ordering::Relaxed), 0);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn from_borrowed_addrefs_and_releases() {
        let obj = MockObject::new(1);
        {
            let p = unsafe { ComPtr::<IUnknown>::from_borrowed(obj.raw()) }.expect("non-null");
            assert_eq!(p.as_raw(), obj.raw());
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 1);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn clone_addrefs_and_each_drop_releases() {
        let obj = MockObject::new(1);
        {
            let p1 = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
            let p2 = p1.clone();
            assert_eq!(p1, p2);
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 1);
            drop(p1);
            assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
            assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn into_raw_transfers_ownership_without_release() {
        let obj = MockObject::new(1);
        let p = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
        let raw = p.into_raw();
        assert_eq!(raw, obj.raw());
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 0);
        // Re-wrap and drop to verify cleanup.
        drop(unsafe { ComPtr::<IUnknown>::from_raw(raw) });
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn com_ref_borrows_without_refcount_traffic() {
        let obj = MockObject::new(1);
        {
            let r = unsafe { ComRef::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
            assert_eq!(r.as_raw(), obj.raw());
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 0);
            let owned = r.to_owned_ptr();
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
            drop(owned);
            assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        }
        // Dropping `ComRef` must not call Release.
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn query_interface_returns_typed_ptr_or_none() {
        let obj = MockObject::new(1);
        let unk = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
        assert!(unk.query::<IMockMissing>().is_none());
        {
            let alt = unk.query::<IMockAlt>().expect("supported IID");
            assert_eq!(alt.as_raw(), obj.raw());
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        drop(unk);
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
    }
}
