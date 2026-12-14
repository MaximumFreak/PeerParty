//! Calling COM objects through their vtables by slot number (windows-sys has the
//! functions but not the interfaces), plus what the video hooks share: GUIDs, a hidden
//! window for throwaway devices, and the HLSL compiler.

use std::ffi::c_void;

use peerparty_base::com::d3d11::{
    ID3D11BlendState, ID3D11DepthStencilState, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, ID3DBlob,
    IDXGIFactory1,
};
#[cfg(test)]
use peerparty_base::com::d3d11::{ID3D11Buffer, ID3D11Device5, ID3D11Fence, IDXGIAdapter};
use peerparty_base::com::{ComIid, ComInterface, ComPtr, Guid as BaseGuid, IUnknown};

pub use crate::sys::com::{Guid, release, vcall};

/// The function at `slot` of `obj`'s vtable.
pub fn slot(obj: usize, slot: usize) -> usize {
    unsafe { *(*(obj as *const *const usize)).add(slot) }
}

/// D3D11_TEXTURE2D_DESC, shared across capture and overlay rendering.
#[repr(C)]
pub(crate) struct Texture2dDesc {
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

/// D3DLOCKED_RECT, shared across Direct3D 9 overlay uploads and CPU readback.
#[repr(C)]
pub(crate) struct LockedRect {
    pub pitch: i32,
    pub bits: *mut u8,
}

/// D3D11_1_UAV_SLOT_COUNT.
pub(crate) const UAV_SLOTS_11_1: usize = 64;

/// D3D11_VIEWPORT.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Viewport {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

/// D3D11_RENDER_TARGET_VIEW_DESC (2D / 2DMS).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct RtvDesc {
    pub format: u32,
    pub dimension: u32,
    pub mip_slice: u32,
    pub pad: [u32; 2],
}

/// DXGI_SWAP_CHAIN_DESC.
#[repr(C)]
pub(crate) struct SwapChainDesc {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) refresh_num: u32,
    pub(crate) refresh_den: u32,
    pub(crate) format: u32,
    pub(crate) scanline: u32,
    pub(crate) scaling: u32,
    pub(crate) sample_count: u32,
    pub(crate) sample_quality: u32,
    pub(crate) usage: u32,
    pub(crate) buffer_count: u32,
    pub(crate) window: usize,
    pub(crate) windowed: i32,
    pub(crate) effect: u32,
    pub(crate) flags: u32,
}

pub const IID_ID3D11DEVICE: Guid = Guid(
    0xdb6f6ddb,
    0xac77,
    0x4e88,
    [0x82, 0x53, 0x81, 0x9d, 0xf9, 0xbb, 0xf1, 0x40],
);
pub const IID_ID3D11TEXTURE2D: Guid = Guid(
    0x6f15aaf2,
    0xd208,
    0x4e89,
    [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
);
pub const IID_ID3D11ON12DEVICE: Guid = Guid(
    0x85611e73,
    0x70a9,
    0x490e,
    [0x96, 0x14, 0xa9, 0xe3, 0x02, 0x77, 0x79, 0x04],
);
pub const IID_ID3D12DEVICE: Guid = Guid(
    0x189819f1,
    0x1db6,
    0x4b57,
    [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
);
pub const IID_ID3D12RESOURCE: Guid = Guid(
    0x696442be,
    0xa72e,
    0x4059,
    [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
);
pub const IID_ID3D12COMMANDQUEUE: Guid = Guid(
    0x0ec870a6,
    0x5d7e,
    0x4c22,
    [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
);
pub const IID_IDXGISWAPCHAIN3: Guid = Guid(
    0x94d99bdb,
    0xf1f8,
    0x4ab0,
    [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1],
);
pub const IID_IDXGIRESOURCE1: Guid = Guid(
    0x30961379,
    0x4609,
    0x4a41,
    [0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1],
);
pub const IID_IDXGIFACTORY1: Guid = Guid(
    0x770aae78,
    0xf26f,
    0x4dba,
    [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
);
#[cfg(test)]
pub const IID_ID3D11DEVICE1: Guid = Guid(
    0xa04bfb29,
    0x08ef,
    0x43d6,
    [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86],
);
pub const IID_ID3D11DEVICE5: Guid = Guid(
    0x8ffde202,
    0xa0e7,
    0x45df,
    [0x9e, 0x01, 0xe8, 0x37, 0x80, 0x1b, 0x5e, 0xa0],
);
pub const IID_ID3D11DEVICECONTEXT4: Guid = Guid(
    0x917600da,
    0xf58c,
    0x4c33,
    [0x98, 0xd8, 0x3e, 0x15, 0xb3, 0x90, 0xfa, 0x24],
);
pub const IID_ID3D11FENCE: Guid = Guid(
    0xaffde9d1,
    0x1df7,
    0x4bb7,
    [0x8a, 0x34, 0x0f, 0x46, 0x25, 0x1d, 0xab, 0x80],
);
pub const IID_ID3D12FENCE: Guid = Guid(
    0x0a753dcf,
    0xc4d8,
    0x4b91,
    [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
);
pub const IID_ID3D12COMMANDALLOCATOR: Guid = Guid(
    0x6102dee4,
    0xaf59,
    0x4b09,
    [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
);
pub const IID_ID3D12GRAPHICSCOMMANDLIST: Guid = Guid(
    0x5b160d0f,
    0xac1b,
    0x4185,
    [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
);

/// QueryInterface; 0 when the object doesn't have that interface.
pub fn query(obj: usize, iid: &Guid) -> usize {
    if obj == 0 {
        return 0;
    }
    let mut out = 0usize;
    let hr = unsafe {
        let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
            std::mem::transmute(slot(obj, 0));
        f(obj, iid, &mut out)
    };
    if hr < 0 { 0 } else { out }
}

pub fn module(name: &str) -> windows_sys::Win32::Foundation::HMODULE {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    unsafe { GetModuleHandleW(w.as_ptr()) }
}

pub fn load(name: &str) -> windows_sys::Win32::Foundation::HMODULE {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    unsafe { LoadLibraryW(w.as_ptr()) }
}

pub fn proc(m: windows_sys::Win32::Foundation::HMODULE, name: &std::ffi::CStr) -> Option<usize> {
    if m.is_null() {
        return None;
    }
    unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(m, name.as_ptr().cast()) }
        .map(|f| f as usize)
}

/// A hidden window for a throwaway device (never shown); destroyed on drop.
pub struct HiddenWindow(pub windows_sys::Win32::Foundation::HWND);

impl HiddenWindow {
    pub fn new() -> Option<HiddenWindow> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
        let h = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                0,
                0,
                64,
                64,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        (!h.is_null()).then_some(HiddenWindow(h))
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
    }
}

/// Compiles HLSL with Windows' own d3dcompiler_47.dll. Returns the bytecode.
pub fn compile(src: &str, entry: &std::ffi::CStr, target: &std::ffi::CStr) -> Option<Vec<u8>> {
    type D3DCompile = unsafe extern "system" fn(
        *const c_void,
        usize,
        *const i8,
        *const c_void,
        *const c_void,
        *const i8,
        *const i8,
        u32,
        u32,
        *mut usize,
        *mut usize,
    ) -> i32;
    let m = load("d3dcompiler_47.dll");
    let f: D3DCompile = unsafe { std::mem::transmute(proc(m, c"D3DCompile")?) };
    let (mut code, mut errors) = (0usize, 0usize);
    let hr = unsafe {
        f(
            src.as_ptr().cast(),
            src.len(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            entry.as_ptr(),
            target.as_ptr(),
            0,
            0,
            &mut code,
            &mut errors,
        )
    };
    drop(unsafe { ComPtr::<IUnknown>::from_raw(errors) });
    if hr < 0 {
        crate::log!("video: shader {entry:?} didn't compile ({hr:#x})");
        return None;
    }
    let Some(blob) = (unsafe { ComPtr::<ID3DBlob>::from_raw(code) }) else {
        crate::log!("video: shader {entry:?} didn't compile ({hr:#x})");
        return None;
    };
    Some(blob.as_bytes().to_vec())
}

// ---------------------------------------------------------------------------
// Typed D3D11 / DXGI COM interfaces & extensions not yet in `peerparty_base`
// ---------------------------------------------------------------------------

pub(crate) struct ID3D11DepthStencilView;
pub(crate) struct ID3D11UnorderedAccessView;
pub(crate) struct ID3D11GeometryShader;
pub(crate) struct ID3D11HullShader;
pub(crate) struct ID3D11DomainShader;
pub(crate) struct IDXGISwapChain;
pub(crate) struct IDXGISwapChain1;
pub(crate) struct IDXGISwapChain3;
pub(crate) struct IDXGIFactory;
pub(crate) struct IDXGIFactory2;
pub(crate) struct IDXGIAdapter1;
pub(crate) struct IDXGIAdapter3;
pub(crate) struct IDXGIOutput;
pub(crate) struct IDXGIOutput1;
pub(crate) struct ID3D12Device;
#[cfg(test)]
pub(crate) struct ID3D11Device1;
#[cfg(test)]
pub(crate) struct ID3D12CommandQueue;
#[cfg(test)]
pub(crate) struct IDXGIFactory4;

unsafe impl ComInterface for ID3D11DepthStencilView {}
unsafe impl ComInterface for ID3D11UnorderedAccessView {}
unsafe impl ComInterface for ID3D11GeometryShader {}
unsafe impl ComInterface for ID3D11HullShader {}
unsafe impl ComInterface for ID3D11DomainShader {}
unsafe impl ComInterface for IDXGISwapChain {}
unsafe impl ComInterface for IDXGISwapChain1 {}
unsafe impl ComInterface for IDXGISwapChain3 {}
unsafe impl ComInterface for IDXGIFactory {}
unsafe impl ComInterface for IDXGIFactory2 {}
unsafe impl ComInterface for IDXGIAdapter1 {}
unsafe impl ComInterface for IDXGIAdapter3 {}
unsafe impl ComInterface for IDXGIOutput {}
unsafe impl ComInterface for IDXGIOutput1 {}
unsafe impl ComInterface for ID3D12Device {}
#[cfg(test)]
unsafe impl ComInterface for ID3D11Device1 {}
#[cfg(test)]
unsafe impl ComInterface for ID3D12CommandQueue {}
#[cfg(test)]
unsafe impl ComInterface for IDXGIFactory4 {}

const fn base_guid(g: Guid) -> BaseGuid {
    BaseGuid(g.0, g.1, g.2, g.3)
}

unsafe impl ComIid for IDXGISwapChain1 {
    const IID: BaseGuid = BaseGuid(
        0x790a45f7,
        0x0d42,
        0x4876,
        [0x98, 0x3a, 0x0a, 0x55, 0xcf, 0xe6, 0xf4, 0xaa],
    );
}

unsafe impl ComIid for IDXGISwapChain3 {
    const IID: BaseGuid = base_guid(IID_IDXGISWAPCHAIN3);
}

unsafe impl ComIid for ID3D12Device {
    const IID: BaseGuid = base_guid(IID_ID3D12DEVICE);
}

#[cfg(test)]
unsafe impl ComIid for ID3D12CommandQueue {
    const IID: BaseGuid = base_guid(IID_ID3D12COMMANDQUEUE);
}

unsafe impl ComIid for IDXGIFactory {
    const IID: BaseGuid = BaseGuid(
        0x7b7166ec,
        0x21c7,
        0x44ae,
        [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
    );
}

unsafe impl ComIid for IDXGIFactory2 {
    const IID: BaseGuid = BaseGuid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    );
}

unsafe impl ComIid for IDXGIAdapter3 {
    const IID: BaseGuid = BaseGuid(
        0x645967a4,
        0x1392,
        0x4310,
        [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
    );
}

unsafe impl ComIid for IDXGIOutput1 {
    const IID: BaseGuid = BaseGuid(
        0x00cddea8,
        0x939b,
        0x4b83,
        [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
    );
}

#[cfg(test)]
unsafe impl ComIid for ID3D11Device1 {
    const IID: BaseGuid = base_guid(IID_ID3D11DEVICE1);
}

#[cfg(test)]
unsafe impl ComIid for IDXGIFactory4 {
    const IID: BaseGuid = BaseGuid(
        0x1bc6ea02,
        0xef36,
        0x464f,
        [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
    );
}

#[cfg(test)]
const IID_IDXGIADAPTER: Guid = Guid(
    0x2411e7e1,
    0x12ac,
    0x4ccf,
    [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
);

/// Current COM reference count (calls `AddRef` then `Release`), for tests.
#[cfg(test)]
pub(crate) fn ref_count<T: ComInterface>(ptr: &ComPtr<T>) -> u32 {
    unsafe {
        let add_ref: unsafe extern "system" fn(usize) -> u32 =
            std::mem::transmute(slot(ptr.as_raw(), 1));
        let rel: unsafe extern "system" fn(usize) -> u32 =
            std::mem::transmute(slot(ptr.as_raw(), 2));
        add_ref(ptr.as_raw());
        rel(ptr.as_raw())
    }
}

/// Extension methods on `ComPtr<ID3D11Device>` beyond `peerparty_base::com::d3d11`.
pub(crate) trait D3d11DeviceExt {
    fn feature_level(&self) -> u32;
    fn create_render_target_view_with_desc(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
        desc: &RtvDesc,
    ) -> Result<ComPtr<ID3D11RenderTargetView>, i32>;
    #[cfg(test)]
    fn create_unordered_access_view<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
        desc: &[u32; 5],
    ) -> Result<ComPtr<ID3D11UnorderedAccessView>, i32>;
}

impl D3d11DeviceExt for ComPtr<ID3D11Device> {
    /// `ID3D11Device::GetFeatureLevel` (slot 37).
    #[inline]
    fn feature_level(&self) -> u32 {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> u32 =
                std::mem::transmute(slot(self.as_raw(), 37));
            f(self.as_raw())
        }
    }

    /// `ID3D11Device::CreateRenderTargetView` (slot 9) with an explicit `RtvDesc`.
    #[inline]
    fn create_render_target_view_with_desc(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
        desc: &RtvDesc,
    ) -> Result<ComPtr<ID3D11RenderTargetView>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const RtvDesc, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 9));
            f(self.as_raw(), resource.as_raw(), desc, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }

    /// `ID3D11Device::CreateUnorderedAccessView` (slot 8).
    #[cfg(test)]
    #[inline]
    fn create_unordered_access_view<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
        desc: &[u32; 5],
    ) -> Result<ComPtr<ID3D11UnorderedAccessView>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const u32, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 8));
            f(self.as_raw(), resource.as_raw(), desc.as_ptr(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

/// Extension methods on `ComPtr<ID3D11RenderTargetView>`.
pub(crate) trait D3d11RtvExt {
    fn desc(&self) -> RtvDesc;
}

impl D3d11RtvExt for ComPtr<ID3D11RenderTargetView> {
    /// `ID3D11RenderTargetView::GetDesc` (slot 8).
    #[inline]
    fn desc(&self) -> RtvDesc {
        let mut d = RtvDesc::default();
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut RtvDesc) -> () =
                std::mem::transmute(slot(self.as_raw(), 8));
            f(self.as_raw(), &mut d);
        }
        d
    }
}

/// Saved output-merger render target views, depth-stencil view, and pixel-shader UAVs.
pub(crate) struct SavedOutputMerger {
    pub rtvs: [Option<ComPtr<ID3D11RenderTargetView>>; 8],
    pub dsv: Option<ComPtr<ID3D11DepthStencilView>>,
    pub uavs: [Option<ComPtr<ID3D11UnorderedAccessView>>; UAV_SLOTS_11_1],
}

/// Extension methods on `ComPtr<ID3D11DeviceContext>` for state backup/restore and drawing.
pub(crate) trait D3d11ContextExt {
    fn ps_set_shader_opt(&self, shader: Option<&ComPtr<ID3D11PixelShader>>);
    fn vs_set_shader_opt(&self, shader: Option<&ComPtr<ID3D11VertexShader>>);
    fn draw(&self, vertex_count: u32, start_vertex: u32);
    fn ia_set_input_layout_opt(&self, layout: Option<&ComPtr<ID3D11InputLayout>>);
    fn gs_set_shader(&self, shader: Option<&ComPtr<ID3D11GeometryShader>>);
    fn om_set_render_targets(
        &self,
        rtvs: &[Option<ComPtr<ID3D11RenderTargetView>>],
        dsv: Option<&ComPtr<ID3D11DepthStencilView>>,
    );
    fn om_set_render_targets_and_uavs(
        &self,
        rtvs: &[Option<ComPtr<ID3D11RenderTargetView>>],
        dsv: Option<&ComPtr<ID3D11DepthStencilView>>,
        uav_start_slot: u32,
        uavs: &[Option<ComPtr<ID3D11UnorderedAccessView>>],
        initial_counts: &[u32],
    );
    fn rs_set_viewports(&self, viewports: &[Viewport]);
    #[cfg(test)]
    fn copy_structure_count(
        &self,
        dst_buffer: &ComPtr<ID3D11Buffer>,
        dst_aligned_byte_offset: u32,
        src_view: &ComPtr<ID3D11UnorderedAccessView>,
    );
    fn hs_set_shader(&self, shader: Option<&ComPtr<ID3D11HullShader>>);
    fn ds_set_shader(&self, shader: Option<&ComPtr<ID3D11DomainShader>>);
    fn ps_get_shader_resource(&self, slot_idx: u32) -> Option<ComPtr<ID3D11ShaderResourceView>>;
    fn ps_get_shader(&self) -> Option<ComPtr<ID3D11PixelShader>>;
    fn ps_get_sampler(&self, slot_idx: u32) -> Option<ComPtr<ID3D11SamplerState>>;
    fn vs_get_shader(&self) -> Option<ComPtr<ID3D11VertexShader>>;
    fn ia_get_input_layout(&self) -> Option<ComPtr<ID3D11InputLayout>>;
    fn gs_get_shader(&self) -> Option<ComPtr<ID3D11GeometryShader>>;
    fn ia_get_primitive_topology(&self) -> u32;
    fn om_get_render_targets_and_uavs(&self, uav_slots: usize) -> SavedOutputMerger;
    fn om_get_blend_state(&self) -> (Option<ComPtr<ID3D11BlendState>>, [f32; 4], u32);
    fn om_get_depth_stencil_state(&self) -> (Option<ComPtr<ID3D11DepthStencilState>>, u32);
    fn rs_get_state(&self) -> Option<ComPtr<ID3D11RasterizerState>>;
    fn rs_get_viewports(&self) -> (u32, [Viewport; 16]);
    fn hs_get_shader(&self) -> Option<ComPtr<ID3D11HullShader>>;
    fn ds_get_shader(&self) -> Option<ComPtr<ID3D11DomainShader>>;
    #[cfg(test)]
    fn clear_state(&self);
}

impl D3d11ContextExt for ComPtr<ID3D11DeviceContext> {
    /// `ID3D11DeviceContext::PSSetShader` (slot 9).
    #[inline]
    fn ps_set_shader_opt(&self, shader: Option<&ComPtr<ID3D11PixelShader>>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const usize, u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 9));
            f(
                self.as_raw(),
                shader.map_or(0, ComPtr::as_raw),
                std::ptr::null(),
                0,
            );
        }
    }

    /// `ID3D11DeviceContext::VSSetShader` (slot 11).
    #[inline]
    fn vs_set_shader_opt(&self, shader: Option<&ComPtr<ID3D11VertexShader>>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const usize, u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 11));
            f(
                self.as_raw(),
                shader.map_or(0, ComPtr::as_raw),
                std::ptr::null(),
                0,
            );
        }
    }

    /// `ID3D11DeviceContext::Draw` (slot 13).
    #[inline]
    fn draw(&self, vertex_count: u32, start_vertex: u32) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 13));
            f(self.as_raw(), vertex_count, start_vertex);
        }
    }

    /// `ID3D11DeviceContext::IASetInputLayout` (slot 17).
    #[inline]
    fn ia_set_input_layout_opt(&self, layout: Option<&ComPtr<ID3D11InputLayout>>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 17));
            f(self.as_raw(), layout.map_or(0, ComPtr::as_raw));
        }
    }

    /// `ID3D11DeviceContext::GSSetShader` (slot 23).
    #[inline]
    fn gs_set_shader(&self, shader: Option<&ComPtr<ID3D11GeometryShader>>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const usize, u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 23));
            f(
                self.as_raw(),
                shader.map_or(0, ComPtr::as_raw),
                std::ptr::null(),
                0,
            );
        }
    }

    /// `ID3D11DeviceContext::OMSetRenderTargets` (slot 33).
    #[inline]
    fn om_set_render_targets(
        &self,
        rtvs: &[Option<ComPtr<ID3D11RenderTargetView>>],
        dsv: Option<&ComPtr<ID3D11DepthStencilView>>,
    ) {
        let mut raw = [0usize; 8];
        let n = rtvs.len().min(raw.len());
        for (dst, src) in raw.iter_mut().zip(rtvs.iter()) {
            *dst = src.as_ref().map_or(0, ComPtr::as_raw);
        }
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const usize, usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 33));
            f(
                self.as_raw(),
                n as u32,
                raw.as_ptr(),
                dsv.map_or(0, ComPtr::as_raw),
            );
        }
    }

    /// `ID3D11DeviceContext::OMSetRenderTargetsAndUnorderedAccessViews` (slot 34).
    #[inline]
    fn om_set_render_targets_and_uavs(
        &self,
        rtvs: &[Option<ComPtr<ID3D11RenderTargetView>>],
        dsv: Option<&ComPtr<ID3D11DepthStencilView>>,
        uav_start_slot: u32,
        uavs: &[Option<ComPtr<ID3D11UnorderedAccessView>>],
        initial_counts: &[u32],
    ) {
        let mut raw_rtvs = [0usize; 8];
        let n_rtvs = rtvs.len().min(raw_rtvs.len());
        for (dst, src) in raw_rtvs.iter_mut().zip(rtvs.iter()) {
            *dst = src.as_ref().map_or(0, ComPtr::as_raw);
        }
        let mut raw_uavs = [0usize; UAV_SLOTS_11_1];
        let n_uavs = uavs.len().min(raw_uavs.len()).min(initial_counts.len());
        for (dst, src) in raw_uavs.iter_mut().zip(uavs.iter()) {
            *dst = src.as_ref().map_or(0, ComPtr::as_raw);
        }
        unsafe {
            let f: unsafe extern "system" fn(
                usize,
                u32,
                *const usize,
                usize,
                u32,
                u32,
                *const usize,
                *const u32,
            ) -> () = std::mem::transmute(slot(self.as_raw(), 34));
            f(
                self.as_raw(),
                n_rtvs as u32,
                raw_rtvs.as_ptr(),
                dsv.map_or(0, ComPtr::as_raw),
                uav_start_slot,
                n_uavs as u32,
                raw_uavs.as_ptr(),
                initial_counts.as_ptr(),
            );
        }
    }

    /// `ID3D11DeviceContext::RSSetViewports` (slot 44).
    #[inline]
    fn rs_set_viewports(&self, viewports: &[Viewport]) {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const Viewport) -> () =
                std::mem::transmute(slot(self.as_raw(), 44));
            f(self.as_raw(), viewports.len() as u32, viewports.as_ptr());
        }
    }

    /// `ID3D11DeviceContext::CopyStructureCount` (slot 49).
    #[cfg(test)]
    #[inline]
    fn copy_structure_count(
        &self,
        dst_buffer: &ComPtr<ID3D11Buffer>,
        dst_aligned_byte_offset: u32,
        src_view: &ComPtr<ID3D11UnorderedAccessView>,
    ) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32, usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 49));
            f(
                self.as_raw(),
                dst_buffer.as_raw(),
                dst_aligned_byte_offset,
                src_view.as_raw(),
            );
        }
    }

    /// `ID3D11DeviceContext::HSSetShader` (slot 60).
    #[inline]
    fn hs_set_shader(&self, shader: Option<&ComPtr<ID3D11HullShader>>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const usize, u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 60));
            f(
                self.as_raw(),
                shader.map_or(0, ComPtr::as_raw),
                std::ptr::null(),
                0,
            );
        }
    }

    /// `ID3D11DeviceContext::DSSetShader` (slot 64).
    #[inline]
    fn ds_set_shader(&self, shader: Option<&ComPtr<ID3D11DomainShader>>) {
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, *const usize, u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 64));
            f(
                self.as_raw(),
                shader.map_or(0, ComPtr::as_raw),
                std::ptr::null(),
                0,
            );
        }
    }

    /// `ID3D11DeviceContext::PSGetShaderResources` (slot 73) for a single slot.
    #[inline]
    fn ps_get_shader_resource(&self, slot_idx: u32) -> Option<ComPtr<ID3D11ShaderResourceView>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *mut usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 73));
            f(self.as_raw(), slot_idx, 1, &mut out);
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::PSGetShader` (slot 74).
    #[inline]
    fn ps_get_shader(&self) -> Option<ComPtr<ID3D11PixelShader>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize, *mut usize, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 74));
            f(
                self.as_raw(),
                &mut out,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::PSGetSamplers` (slot 75) for a single slot.
    #[inline]
    fn ps_get_sampler(&self, slot_idx: u32) -> Option<ComPtr<ID3D11SamplerState>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *mut usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 75));
            f(self.as_raw(), slot_idx, 1, &mut out);
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::VSGetShader` (slot 76).
    #[inline]
    fn vs_get_shader(&self) -> Option<ComPtr<ID3D11VertexShader>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize, *mut usize, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 76));
            f(
                self.as_raw(),
                &mut out,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::IAGetInputLayout` (slot 78).
    #[inline]
    fn ia_get_input_layout(&self) -> Option<ComPtr<ID3D11InputLayout>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 78));
            f(self.as_raw(), &mut out);
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::GSGetShader` (slot 82).
    #[inline]
    fn gs_get_shader(&self) -> Option<ComPtr<ID3D11GeometryShader>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize, *mut usize, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 82));
            f(
                self.as_raw(),
                &mut out,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::IAGetPrimitiveTopology` (slot 83).
    #[inline]
    fn ia_get_primitive_topology(&self) -> u32 {
        let mut topology = 0u32;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 83));
            f(self.as_raw(), &mut topology);
        }
        topology
    }

    /// `ID3D11DeviceContext::OMGetRenderTargetsAndUnorderedAccessViews` (slot 90).
    #[inline]
    fn om_get_render_targets_and_uavs(&self, uav_slots: usize) -> SavedOutputMerger {
        let mut raw_rtvs = [0usize; 8];
        let mut raw_dsv = 0usize;
        let mut raw_uavs = [0usize; UAV_SLOTS_11_1];
        let count = uav_slots.min(UAV_SLOTS_11_1) as u32;
        unsafe {
            let f: unsafe extern "system" fn(
                usize,
                u32,
                *mut usize,
                *mut usize,
                u32,
                u32,
                *mut usize,
            ) -> () = std::mem::transmute(slot(self.as_raw(), 90));
            f(
                self.as_raw(),
                8,
                raw_rtvs.as_mut_ptr(),
                &mut raw_dsv,
                0,
                count,
                raw_uavs.as_mut_ptr(),
            );
            SavedOutputMerger {
                rtvs: std::array::from_fn(|i| ComPtr::from_raw(raw_rtvs[i])),
                dsv: ComPtr::from_raw(raw_dsv),
                uavs: std::array::from_fn(|i| ComPtr::from_raw(raw_uavs[i])),
            }
        }
    }

    /// `ID3D11DeviceContext::OMGetBlendState` (slot 91).
    #[inline]
    fn om_get_blend_state(&self) -> (Option<ComPtr<ID3D11BlendState>>, [f32; 4], u32) {
        let (mut blend, mut factor, mut mask) = (0usize, [0f32; 4], 0u32);
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize, *mut f32, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 91));
            f(self.as_raw(), &mut blend, factor.as_mut_ptr(), &mut mask);
            (ComPtr::from_raw(blend), factor, mask)
        }
    }

    /// `ID3D11DeviceContext::OMGetDepthStencilState` (slot 92).
    #[inline]
    fn om_get_depth_stencil_state(&self) -> (Option<ComPtr<ID3D11DepthStencilState>>, u32) {
        let (mut depth, mut stencil_ref) = (0usize, 0u32);
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 92));
            f(self.as_raw(), &mut depth, &mut stencil_ref);
            (ComPtr::from_raw(depth), stencil_ref)
        }
    }

    /// `ID3D11DeviceContext::RSGetState` (slot 94).
    #[inline]
    fn rs_get_state(&self) -> Option<ComPtr<ID3D11RasterizerState>> {
        let mut raster = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 94));
            f(self.as_raw(), &mut raster);
            ComPtr::from_raw(raster)
        }
    }

    /// `ID3D11DeviceContext::RSGetViewports` (slot 95).
    #[inline]
    fn rs_get_viewports(&self) -> (u32, [Viewport; 16]) {
        let mut nvp = 16u32;
        let mut vps = [Viewport::default(); 16];
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut u32, *mut Viewport) -> () =
                std::mem::transmute(slot(self.as_raw(), 95));
            f(self.as_raw(), &mut nvp, vps.as_mut_ptr());
        }
        (nvp, vps)
    }

    /// `ID3D11DeviceContext::HSGetShader` (slot 98).
    #[inline]
    fn hs_get_shader(&self) -> Option<ComPtr<ID3D11HullShader>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize, *mut usize, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 98));
            f(
                self.as_raw(),
                &mut out,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::DSGetShader` (slot 102).
    #[inline]
    fn ds_get_shader(&self) -> Option<ComPtr<ID3D11DomainShader>> {
        let mut out = 0usize;
        unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize, *mut usize, *mut u32) -> () =
                std::mem::transmute(slot(self.as_raw(), 102));
            f(
                self.as_raw(),
                &mut out,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            ComPtr::from_raw(out)
        }
    }

    /// `ID3D11DeviceContext::ClearState` (slot 110).
    #[cfg(test)]
    #[inline]
    fn clear_state(&self) {
        unsafe {
            let f: unsafe extern "system" fn(usize) -> () =
                std::mem::transmute(slot(self.as_raw(), 110));
            f(self.as_raw());
        }
    }
}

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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const BaseGuid, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 6));
            f(self.as_raw(), &U::IID, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDXGISwapChain::GetDevice` (slot 7) for `ID3D11Device`.
    #[inline]
    fn device_d3d11(&self) -> Option<ComPtr<ID3D11Device>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 7));
            f(self.as_raw(), &IID_ID3D11DEVICE, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDXGISwapChain::GetDevice` (slot 7) for `ID3D12Device`.
    #[inline]
    fn device_d3d12(&self) -> Option<ComPtr<ID3D12Device>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 7));
            f(self.as_raw(), &IID_ID3D12DEVICE, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDXGISwapChain::Present` (slot 8).
    #[cfg(test)]
    #[inline]
    fn present(&self, sync_interval: u32, flags: u32) -> i32 {
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 8));
            f(self.as_raw(), sync_interval, flags)
        }
    }

    /// `IDXGISwapChain::GetBuffer` (slot 9) for `ID3D11Texture2D`.
    #[inline]
    fn get_buffer_d3d11(&self, buffer: u32) -> Option<ComPtr<ID3D11Texture2D>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 9));
            f(self.as_raw(), buffer, &IID_ID3D11TEXTURE2D, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDXGISwapChain::GetDesc` (slot 12).
    #[inline]
    fn desc(&self) -> Result<SwapChainDesc, i32> {
        let mut d: SwapChainDesc = unsafe { std::mem::zeroed() };
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut SwapChainDesc) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 12));
            f(self.as_raw(), &mut d)
        };
        if hr < 0 {
            return Err(hr);
        }
        Ok(d)
    }

    /// `IDXGISwapChain::GetContainingOutput` (slot 15).
    #[inline]
    fn containing_output(&self) -> Option<ComPtr<IDXGIOutput>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 15));
            f(self.as_raw(), &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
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

/// Extension methods on `ComPtr<IDXGISwapChain1>`.
pub(crate) trait DxgiSwapChain1Ext {
    fn present1_slot(&self) -> usize;
}

impl DxgiSwapChain1Ext for ComPtr<IDXGISwapChain1> {
    #[inline]
    fn present1_slot(&self) -> usize {
        slot(self.as_raw(), 22)
    }
}

/// Extension methods on `ComPtr<IDXGISwapChain3>`.
pub(crate) trait DxgiSwapChain3Ext {
    fn set_color_space1_slot(&self) -> usize;
    fn resize_buffers1_slot(&self) -> usize;
}

impl DxgiSwapChain3Ext for ComPtr<IDXGISwapChain3> {
    #[inline]
    fn set_color_space1_slot(&self) -> usize {
        slot(self.as_raw(), 38)
    }

    #[inline]
    fn resize_buffers1_slot(&self) -> usize {
        slot(self.as_raw(), 39)
    }
}

#[cfg(test)]
pub(crate) trait D3d12DeviceExt {
    fn create_command_queue(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12CommandQueue>, i32>;
}

#[cfg(test)]
impl D3d12DeviceExt for ComPtr<ID3D12Device> {
    /// `ID3D12Device::CreateCommandQueue` (slot 8).
    #[inline]
    fn create_command_queue(&self, desc: &[u32; 4]) -> Result<ComPtr<ID3D12CommandQueue>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                *const u32,
                *const BaseGuid,
                *mut usize,
            ) -> i32 = std::mem::transmute(slot(self.as_raw(), 8));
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
}

pub(crate) trait DxgiFactoryExt {
    fn make_window_association_slot(&self) -> usize;
    fn create_swap_chain_slot(&self) -> usize;
}

impl DxgiFactoryExt for ComPtr<IDXGIFactory> {
    #[inline]
    fn make_window_association_slot(&self) -> usize {
        slot(self.as_raw(), 8)
    }

    #[inline]
    fn create_swap_chain_slot(&self) -> usize {
        slot(self.as_raw(), 10)
    }
}

pub(crate) trait DxgiFactory1Ext {
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>>;
}

impl DxgiFactory1Ext for ComPtr<IDXGIFactory1> {
    /// `IDXGIFactory1::EnumAdapters1` (slot 12).
    #[inline]
    fn enum_adapters1(&self, index: u32) -> Option<ComPtr<IDXGIAdapter1>> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 12));
            f(self.as_raw(), index, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }
}

pub(crate) trait DxgiFactory2Ext {
    fn create_swap_chain_for_hwnd_slot(&self) -> usize;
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

    /// `IDXGIFactory2::CreateSwapChainForHwnd` (slot 15).
    #[cfg(test)]
    #[inline]
    fn create_swap_chain_for_hwnd(
        &self,
        device_or_queue: usize,
        hwnd: usize,
        desc: &[u32; 12],
    ) -> Result<ComPtr<IDXGISwapChain>, i32> {
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                usize,
                usize,
                *const u32,
                usize,
                usize,
                *mut usize,
            ) -> i32 = std::mem::transmute(slot(self.as_raw(), 15));
            f(
                self.as_raw(),
                device_or_queue,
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 27));
            f(self.as_raw(), &IID_IDXGIADAPTER, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}

/// `DXGI_ADAPTER_DESC1` (ABI-exact on x86 and x64).
#[repr(C)]
#[allow(dead_code)]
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 7));
            f(self.as_raw(), index, &mut out)
        };
        if hr < 0 {
            return None;
        }
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDXGIAdapter1::GetDesc1` (slot 10).
    #[inline]
    fn desc1(&self) -> Result<AdapterDesc1, i32> {
        let mut d: AdapterDesc1 = unsafe { std::mem::zeroed() };
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut AdapterDesc1) -> i32 =
                std::mem::transmute(slot(self.as_raw(), 10));
            f(self.as_raw(), &mut d)
        };
        if hr < 0 {
            return Err(hr);
        }
        Ok(d)
    }
}

pub(crate) trait DxgiAdapter3Ext {
    fn query_video_memory_info_slot(&self) -> usize;
}

impl DxgiAdapter3Ext for ComPtr<IDXGIAdapter3> {
    /// `IDXGIAdapter3::QueryVideoMemoryInfo` (slot 14).
    #[inline]
    fn query_video_memory_info_slot(&self) -> usize {
        slot(self.as_raw(), 14)
    }
}

pub(crate) trait DxgiOutputExt {
    fn get_desc_slot(&self) -> usize;
    fn get_display_mode_list_slot(&self) -> usize;
    fn find_closest_matching_mode_slot(&self) -> usize;
}

impl DxgiOutputExt for ComPtr<IDXGIOutput> {
    #[inline]
    fn get_desc_slot(&self) -> usize {
        slot(self.as_raw(), 7)
    }

    #[inline]
    fn get_display_mode_list_slot(&self) -> usize {
        slot(self.as_raw(), 8)
    }

    #[inline]
    fn find_closest_matching_mode_slot(&self) -> usize {
        slot(self.as_raw(), 9)
    }
}

pub(crate) trait DxgiOutput1Ext {
    fn get_display_mode_list1_slot(&self) -> usize;
    fn find_closest_matching_mode1_slot(&self) -> usize;
}

impl DxgiOutput1Ext for ComPtr<IDXGIOutput1> {
    #[inline]
    fn get_display_mode_list1_slot(&self) -> usize {
        slot(self.as_raw(), 19)
    }

    #[inline]
    fn find_closest_matching_mode1_slot(&self) -> usize {
        slot(self.as_raw(), 20)
    }
}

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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                windows_sys::Win32::Foundation::HANDLE,
                *const Guid,
                *mut usize,
            ) -> i32 = std::mem::transmute(slot(self.as_raw(), 48));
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
        let mut out = 0usize;
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                usize,
                windows_sys::Win32::Foundation::HANDLE,
                *const BaseGuid,
                *mut usize,
            ) -> i32 = std::mem::transmute(slot(self.as_raw(), 67));
            f(self.as_raw(), handle, &ID3D11Fence::IID, &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        unsafe { ComPtr::from_raw(out) }.ok_or(hr)
    }
}
