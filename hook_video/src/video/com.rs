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

pub use crate::sys::com::Guid;

/// The function at `slot` of `obj`'s vtable.
pub fn slot(obj: usize, slot: usize) -> usize {
    unsafe { *(*(obj as *const *const usize)).add(slot) }
}

/// Declares zero-sized COM interface marker types with `ComInterface` and optional `ComIid` impls.
macro_rules! com_interfaces {
    ($(#[$meta:meta])* $vis:vis struct $name:ident = $iid:expr; $($rest:tt)*) => {
        $(#[$meta])*
        $vis struct $name;
        $(#[$meta])*
        unsafe impl ::peerparty_base::com::ComInterface for $name {}
        $(#[$meta])*
        unsafe impl ::peerparty_base::com::ComIid for $name {
            const IID: ::peerparty_base::com::Guid = $iid;
        }
        $crate::video::com::com_interfaces!($($rest)*);
    };
    ($(#[$meta:meta])* $vis:vis struct $name:ident; $($rest:tt)*) => {
        $(#[$meta])*
        $vis struct $name;
        $(#[$meta])*
        unsafe impl ::peerparty_base::com::ComInterface for $name {}
        $crate::video::com::com_interfaces!($($rest)*);
    };
    () => {};
}
pub(crate) use com_interfaces;

/// Calls COM vtable `slot` on raw COM pointer `obj` with typed `extern "system"` arguments.
///
/// Pairing each argument value with its ABI type (`arg => Type`) eliminates manual
/// `std::mem::transmute` boilerplate and prevents positional type/argument mismatches.
macro_rules! com_call {
    ($obj:expr, $slot:expr, ($($arg:expr => $ty:ty),* $(,)?) -> $ret:ty) => {{
        let __com_obj: usize = $obj;
        unsafe {
            let __com_fn: unsafe extern "system" fn(usize $(, $ty)*) -> $ret =
                ::std::mem::transmute($crate::video::com::slot(__com_obj, $slot));
            __com_fn(__com_obj $(, $arg)*)
        }
    }};
    ($obj:expr, $slot:expr, ($($arg:expr => $ty:ty),* $(,)?)) => {
        $crate::video::com::com_call!($obj, $slot, ($($arg => $ty),*) -> ())
    };
}
pub(crate) use com_call;

/// Calls a COM method whose trailing out-parameter is `*mut usize` returning `HRESULT`,
/// wrapping a non-negative result in `Option<ComPtr<_>>`.
macro_rules! com_call_ptr_opt {
    ($obj:expr, $slot:expr, ($($arg:expr => $ty:ty),* $(,)?)) => {{
        let mut __com_out = 0usize;
        let __com_hr: i32 = $crate::video::com::com_call!(
            $obj,
            $slot,
            ($($arg => $ty,)* &mut __com_out => *mut usize) -> i32
        );
        if __com_hr < 0 {
            None
        } else {
            unsafe { ::peerparty_base::com::ComPtr::from_raw(__com_out) }
        }
    }};
}
pub(crate) use com_call_ptr_opt;

/// Calls a COM method whose trailing out-parameter is `*mut usize` returning `HRESULT`,
/// wrapping the result in `Result<ComPtr<_>, i32>`.
macro_rules! com_call_ptr_res {
    ($obj:expr, $slot:expr, ($($arg:expr => $ty:ty),* $(,)?)) => {{
        let mut __com_out = 0usize;
        let __com_hr: i32 = $crate::video::com::com_call!(
            $obj,
            $slot,
            ($($arg => $ty,)* &mut __com_out => *mut usize) -> i32
        );
        if __com_hr < 0 {
            Err(__com_hr)
        } else {
            unsafe { ::peerparty_base::com::ComPtr::from_raw(__com_out) }.ok_or(__com_hr)
        }
    }};
}
pub(crate) use com_call_ptr_res;

/// Calls a COM method whose trailing out-parameter is `*mut Out` returning `HRESULT`,
/// returning `Result<Out, i32>`.
macro_rules! com_call_out_res {
    ($obj:expr, $slot:expr, ($($arg:expr => $ty:ty),* $(,)?) => $out:ty) => {{
        let mut __com_out: $out = unsafe { ::std::mem::zeroed() };
        let __com_hr: i32 = $crate::video::com::com_call!(
            $obj,
            $slot,
            ($($arg => $ty,)* &mut __com_out => *mut $out) -> i32
        );
        if __com_hr < 0 {
            Err(__com_hr)
        } else {
            Ok(__com_out)
        }
    }};
}
#[cfg(test)]
pub(crate) use com_call_out_res;

/// Calls a COM method whose trailing out-parameter is `*mut Out` returning `HRESULT`,
/// returning `Option<Out>`.
macro_rules! com_call_out_opt {
    ($obj:expr, $slot:expr, ($($arg:expr => $ty:ty),* $(,)?) => $out:ty) => {{
        let mut __com_out: $out = unsafe { ::std::mem::zeroed() };
        let __com_hr: i32 = $crate::video::com::com_call!(
            $obj,
            $slot,
            ($($arg => $ty,)* &mut __com_out => *mut $out) -> i32
        );
        (__com_hr >= 0).then_some(__com_out)
    }};
}
pub(crate) use com_call_out_opt;

/// Calls a COM method using the MSVC C++ hidden-sret ABI (`fn(this, out: *mut Out) -> *mut Out`)
/// used by D3D12 value-returning methods such as `ID3D12Resource::GetDesc` and
/// `ID3D12CommandQueue::GetDesc`, returning the populated `Out`.
macro_rules! com_call_sret {
    ($obj:expr, $slot:expr => $out:ty) => {{
        let mut __com_out: $out = unsafe { ::std::mem::zeroed() };
        $crate::video::com::com_call!($obj, $slot, (&mut __com_out => *mut $out) -> *mut $out);
        __com_out
    }};
}
pub(crate) use com_call_sret;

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

/// ReShade's `IID_UnwrappedObject` (`{7F2C9A11-3B4E-4D6A-812F-5E9CD37A1B42}`).
///
/// Querying this IID on a ReShade COM proxy returns an `AddRef`'d pointer to the
/// underlying runtime COM object so vtable hooks and `D3D11On12CreateDevice` target the
/// real DirectX/DXGI object rather than ReShade's wrapper.
pub const IID_UNWRAPPED_OBJECT: Guid = Guid(
    0x7F2C9A11,
    0x3B4E,
    0x4D6A,
    [0x81, 0x2F, 0x5E, 0x9C, 0xD3, 0x7A, 0x1B, 0x42],
);

/// Queries `obj` for ReShade's `IID_UNWRAPPED_OBJECT` (`IUnknown::QueryInterface`, slot 0).
///
/// Returns `Some(ComPtr<T>)` owning the `AddRef`'d underlying COM object when `obj` is a
/// ReShade proxy, or `None` when `obj == 0` or the object does not implement
/// `IID_UNWRAPPED_OBJECT`. The returned `ComPtr<T>` calls `Release` on drop.
///
/// # Safety
/// If non-zero, `obj` must be a valid COM interface pointer whose vtable starts with
/// `IUnknown` and whose unwrapped target implements `T`.
pub(crate) unsafe fn unwrap_reshade<T: ComInterface>(obj: usize) -> Option<ComPtr<T>> {
    if obj == 0 {
        return None;
    }
    com_call_ptr_opt!(obj, 0, (&IID_UNWRAPPED_OBJECT => *const Guid))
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

const fn base_guid(g: Guid) -> BaseGuid {
    BaseGuid(g.0, g.1, g.2, g.3)
}

com_interfaces! {
    pub(crate) struct ID3D11DepthStencilView;
    pub(crate) struct ID3D11UnorderedAccessView;
    pub(crate) struct ID3D11GeometryShader;
    pub(crate) struct ID3D11HullShader;
    pub(crate) struct ID3D11DomainShader;
    pub(crate) struct IDXGISwapChain;
    pub(crate) struct IDXGISwapChain1 = BaseGuid(
        0x790a45f7,
        0x0d42,
        0x4876,
        [0x98, 0x3a, 0x0a, 0x55, 0xcf, 0xe6, 0xf4, 0xaa],
    );
    pub(crate) struct IDXGISwapChain3 = base_guid(IID_IDXGISWAPCHAIN3);
    pub(crate) struct IDXGIFactory = BaseGuid(
        0x7b7166ec,
        0x21c7,
        0x44ae,
        [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
    );
    pub(crate) struct IDXGIFactory2 = BaseGuid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    );
    pub(crate) struct IDXGIAdapter1;
    pub(crate) struct IDXGIAdapter3 = BaseGuid(
        0x645967a4,
        0x1392,
        0x4310,
        [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
    );
    pub(crate) struct IDXGIOutput;
    pub(crate) struct IDXGIOutput1 = BaseGuid(
        0x00cddea8,
        0x939b,
        0x4b83,
        [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
    );
    pub(crate) struct ID3D12Device = base_guid(IID_ID3D12DEVICE);
    #[cfg(test)]
    pub(crate) struct ID3D11Device1 = base_guid(IID_ID3D11DEVICE1);
    #[cfg(test)]
    pub(crate) struct ID3D12CommandQueue = base_guid(IID_ID3D12COMMANDQUEUE);
    #[cfg(test)]
    pub(crate) struct IDXGIFactory4 = BaseGuid(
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
    com_call!(ptr.as_raw(), 1, () -> u32);
    com_call!(ptr.as_raw(), 2, () -> u32)
}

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
                    slot(self.as_raw(), $slot)
                }
            )*
        }
    };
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
        com_call!(self.as_raw(), 37, () -> u32)
    }

    /// `ID3D11Device::CreateRenderTargetView` (slot 9) with an explicit `RtvDesc`.
    #[inline]
    fn create_render_target_view_with_desc(
        &self,
        resource: &ComPtr<ID3D11Texture2D>,
        desc: &RtvDesc,
    ) -> Result<ComPtr<ID3D11RenderTargetView>, i32> {
        com_call_ptr_res!(self.as_raw(), 9, (resource.as_raw() => usize, desc => *const RtvDesc))
    }

    /// `ID3D11Device::CreateUnorderedAccessView` (slot 8).
    #[cfg(test)]
    #[inline]
    fn create_unordered_access_view<R: ComInterface>(
        &self,
        resource: &ComPtr<R>,
        desc: &[u32; 5],
    ) -> Result<ComPtr<ID3D11UnorderedAccessView>, i32> {
        com_call_ptr_res!(self.as_raw(), 8, (resource.as_raw() => usize, desc.as_ptr() => *const u32))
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
        com_call!(self.as_raw(), 8, (&mut d => *mut RtvDesc));
        d
    }
}

/// Saved output-merger render target views, depth-stencil view, and pixel-shader UAVs.
pub(crate) struct SavedOutputMerger {
    pub rtvs: [Option<ComPtr<ID3D11RenderTargetView>>; 8],
    pub dsv: Option<ComPtr<ID3D11DepthStencilView>>,
    pub uavs: [Option<ComPtr<ID3D11UnorderedAccessView>>; UAV_SLOTS_11_1],
}

#[inline]
fn set_d3d11_shader<S: ComInterface>(
    ctx: &ComPtr<ID3D11DeviceContext>,
    slot_idx: usize,
    shader: Option<&ComPtr<S>>,
) {
    com_call!(
        ctx.as_raw(),
        slot_idx,
        (shader.map_or(0, ComPtr::as_raw) => usize, std::ptr::null() => *const usize, 0 => u32)
    );
}

#[inline]
fn get_d3d11_shader<S: ComInterface>(
    ctx: &ComPtr<ID3D11DeviceContext>,
    slot_idx: usize,
) -> Option<ComPtr<S>> {
    let mut out = 0usize;
    com_call!(
        ctx.as_raw(),
        slot_idx,
        (&mut out => *mut usize, std::ptr::null_mut() => *mut usize, std::ptr::null_mut() => *mut u32)
    );
    unsafe { ComPtr::from_raw(out) }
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
        set_d3d11_shader(self, 9, shader);
    }

    /// `ID3D11DeviceContext::VSSetShader` (slot 11).
    #[inline]
    fn vs_set_shader_opt(&self, shader: Option<&ComPtr<ID3D11VertexShader>>) {
        set_d3d11_shader(self, 11, shader);
    }

    /// `ID3D11DeviceContext::Draw` (slot 13).
    #[inline]
    fn draw(&self, vertex_count: u32, start_vertex: u32) {
        com_call!(self.as_raw(), 13, (vertex_count => u32, start_vertex => u32));
    }

    /// `ID3D11DeviceContext::IASetInputLayout` (slot 17).
    #[inline]
    fn ia_set_input_layout_opt(&self, layout: Option<&ComPtr<ID3D11InputLayout>>) {
        com_call!(self.as_raw(), 17, (layout.map_or(0, ComPtr::as_raw) => usize));
    }

    /// `ID3D11DeviceContext::GSSetShader` (slot 23).
    #[inline]
    fn gs_set_shader(&self, shader: Option<&ComPtr<ID3D11GeometryShader>>) {
        set_d3d11_shader(self, 23, shader);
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
        com_call!(
            self.as_raw(),
            33,
            (n as u32 => u32, raw.as_ptr() => *const usize, dsv.map_or(0, ComPtr::as_raw) => usize)
        );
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
        com_call!(
            self.as_raw(),
            34,
            (
                n_rtvs as u32 => u32,
                raw_rtvs.as_ptr() => *const usize,
                dsv.map_or(0, ComPtr::as_raw) => usize,
                uav_start_slot => u32,
                n_uavs as u32 => u32,
                raw_uavs.as_ptr() => *const usize,
                initial_counts.as_ptr() => *const u32,
            )
        );
    }

    /// `ID3D11DeviceContext::RSSetViewports` (slot 44).
    #[inline]
    fn rs_set_viewports(&self, viewports: &[Viewport]) {
        com_call!(
            self.as_raw(),
            44,
            (viewports.len() as u32 => u32, viewports.as_ptr() => *const Viewport)
        );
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
        com_call!(
            self.as_raw(),
            49,
            (dst_buffer.as_raw() => usize, dst_aligned_byte_offset => u32, src_view.as_raw() => usize)
        );
    }

    /// `ID3D11DeviceContext::HSSetShader` (slot 60).
    #[inline]
    fn hs_set_shader(&self, shader: Option<&ComPtr<ID3D11HullShader>>) {
        set_d3d11_shader(self, 60, shader);
    }

    /// `ID3D11DeviceContext::DSSetShader` (slot 64).
    #[inline]
    fn ds_set_shader(&self, shader: Option<&ComPtr<ID3D11DomainShader>>) {
        set_d3d11_shader(self, 64, shader);
    }

    /// `ID3D11DeviceContext::PSGetShaderResources` (slot 73) for a single slot.
    #[inline]
    fn ps_get_shader_resource(&self, slot_idx: u32) -> Option<ComPtr<ID3D11ShaderResourceView>> {
        let mut out = 0usize;
        com_call!(self.as_raw(), 73, (slot_idx => u32, 1 => u32, &mut out => *mut usize));
        unsafe { ComPtr::from_raw(out) }
    }

    /// `ID3D11DeviceContext::PSGetShader` (slot 74).
    #[inline]
    fn ps_get_shader(&self) -> Option<ComPtr<ID3D11PixelShader>> {
        get_d3d11_shader(self, 74)
    }

    /// `ID3D11DeviceContext::PSGetSamplers` (slot 75) for a single slot.
    #[inline]
    fn ps_get_sampler(&self, slot_idx: u32) -> Option<ComPtr<ID3D11SamplerState>> {
        let mut out = 0usize;
        com_call!(self.as_raw(), 75, (slot_idx => u32, 1 => u32, &mut out => *mut usize));
        unsafe { ComPtr::from_raw(out) }
    }

    /// `ID3D11DeviceContext::VSGetShader` (slot 76).
    #[inline]
    fn vs_get_shader(&self) -> Option<ComPtr<ID3D11VertexShader>> {
        get_d3d11_shader(self, 76)
    }

    /// `ID3D11DeviceContext::IAGetInputLayout` (slot 78).
    #[inline]
    fn ia_get_input_layout(&self) -> Option<ComPtr<ID3D11InputLayout>> {
        let mut out = 0usize;
        com_call!(self.as_raw(), 78, (&mut out => *mut usize));
        unsafe { ComPtr::from_raw(out) }
    }

    /// `ID3D11DeviceContext::GSGetShader` (slot 82).
    #[inline]
    fn gs_get_shader(&self) -> Option<ComPtr<ID3D11GeometryShader>> {
        get_d3d11_shader(self, 82)
    }

    /// `ID3D11DeviceContext::IAGetPrimitiveTopology` (slot 83).
    #[inline]
    fn ia_get_primitive_topology(&self) -> u32 {
        let mut topology = 0u32;
        com_call!(self.as_raw(), 83, (&mut topology => *mut u32));
        topology
    }

    /// `ID3D11DeviceContext::OMGetRenderTargetsAndUnorderedAccessViews` (slot 90).
    #[inline]
    fn om_get_render_targets_and_uavs(&self, uav_slots: usize) -> SavedOutputMerger {
        let mut raw_rtvs = [0usize; 8];
        let mut raw_dsv = 0usize;
        let mut raw_uavs = [0usize; UAV_SLOTS_11_1];
        let count = uav_slots.min(UAV_SLOTS_11_1) as u32;
        com_call!(
            self.as_raw(),
            90,
            (
                8 => u32,
                raw_rtvs.as_mut_ptr() => *mut usize,
                &mut raw_dsv => *mut usize,
                0 => u32,
                count => u32,
                raw_uavs.as_mut_ptr() => *mut usize,
            )
        );
        unsafe {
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
        com_call!(
            self.as_raw(),
            91,
            (&mut blend => *mut usize, factor.as_mut_ptr() => *mut f32, &mut mask => *mut u32)
        );
        (unsafe { ComPtr::from_raw(blend) }, factor, mask)
    }

    /// `ID3D11DeviceContext::OMGetDepthStencilState` (slot 92).
    #[inline]
    fn om_get_depth_stencil_state(&self) -> (Option<ComPtr<ID3D11DepthStencilState>>, u32) {
        let (mut depth, mut stencil_ref) = (0usize, 0u32);
        com_call!(self.as_raw(), 92, (&mut depth => *mut usize, &mut stencil_ref => *mut u32));
        (unsafe { ComPtr::from_raw(depth) }, stencil_ref)
    }

    /// `ID3D11DeviceContext::RSGetState` (slot 94).
    #[inline]
    fn rs_get_state(&self) -> Option<ComPtr<ID3D11RasterizerState>> {
        let mut raster = 0usize;
        com_call!(self.as_raw(), 94, (&mut raster => *mut usize));
        unsafe { ComPtr::from_raw(raster) }
    }

    /// `ID3D11DeviceContext::RSGetViewports` (slot 95).
    #[inline]
    fn rs_get_viewports(&self) -> (u32, [Viewport; 16]) {
        let mut nvp = 16u32;
        let mut vps = [Viewport::default(); 16];
        com_call!(self.as_raw(), 95, (&mut nvp => *mut u32, vps.as_mut_ptr() => *mut Viewport));
        (nvp, vps)
    }

    /// `ID3D11DeviceContext::HSGetShader` (slot 98).
    #[inline]
    fn hs_get_shader(&self) -> Option<ComPtr<ID3D11HullShader>> {
        get_d3d11_shader(self, 98)
    }

    /// `ID3D11DeviceContext::DSGetShader` (slot 102).
    #[inline]
    fn ds_get_shader(&self) -> Option<ComPtr<ID3D11DomainShader>> {
        get_d3d11_shader(self, 102)
    }

    /// `ID3D11DeviceContext::ClearState` (slot 110).
    #[cfg(test)]
    #[inline]
    fn clear_state(&self) {
        com_call!(self.as_raw(), 110, ());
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
#[allow(dead_code, reason = "mirrors C ABI DXGI_ADAPTER_DESC1 layout")]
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use peerparty_base::com::{ComIid, ComPtr, Guid as BaseGuid};

    use super::slot;

    const S_OK: i32 = 0;
    const E_FAIL: i32 = -2147467259; // 0x80004005
    const E_INVALIDARG: i32 = -2147024809; // 0x80070057

    const TEST_IID: BaseGuid = BaseGuid(
        0x11223344,
        0x5566,
        0x7788,
        [0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00],
    );

    com_interfaces! {
        struct IFakeCom = TEST_IID;
    }

    com_slot_ext!(trait FakeSlotExt for IFakeCom {
        add_pair_slot => 3,
        set_tag_slot => 4,
    });

    #[repr(C)]
    struct FakeVtbl {
        query_interface: unsafe extern "system" fn(usize, *const BaseGuid, *mut usize) -> i32,
        add_ref: unsafe extern "system" fn(usize) -> u32,
        release: unsafe extern "system" fn(usize) -> u32,
        add_pair: unsafe extern "system" fn(usize, u32, u32) -> u32,
        set_tag: unsafe extern "system" fn(usize, u32),
        get_child: unsafe extern "system" fn(usize, i32, *mut usize) -> i32,
        get_pair: unsafe extern "system" fn(usize, u32, *mut [u32; 2]) -> i32,
        get_sret: unsafe extern "system" fn(usize, *mut [u32; 2]) -> *mut [u32; 2],
    }

    #[repr(C)]
    struct FakeObj {
        vtbl: *const FakeVtbl,
        refs: AtomicU32,
        tag: AtomicU32,
    }

    unsafe extern "system" fn fake_qi(_this: usize, _iid: *const BaseGuid, out: *mut usize) -> i32 {
        if !out.is_null() {
            unsafe { *out = 0 };
        }
        E_FAIL
    }

    unsafe extern "system" fn fake_add_ref(this: usize) -> u32 {
        let obj = unsafe { &*(this as *const FakeObj) };
        obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn fake_release(this: usize) -> u32 {
        let obj = unsafe { &*(this as *const FakeObj) };
        obj.refs.fetch_sub(1, Ordering::Relaxed).saturating_sub(1)
    }

    unsafe extern "system" fn fake_add_pair(this: usize, a: u32, b: u32) -> u32 {
        let obj = unsafe { &*(this as *const FakeObj) };
        a + b + obj.tag.load(Ordering::Relaxed)
    }

    unsafe extern "system" fn fake_set_tag(this: usize, tag: u32) {
        let obj = unsafe { &*(this as *const FakeObj) };
        obj.tag.store(tag, Ordering::Relaxed);
    }

    unsafe extern "system" fn fake_get_child(this: usize, mode: i32, out: *mut usize) -> i32 {
        match mode {
            0 => {
                unsafe { fake_add_ref(this) };
                unsafe { *out = this };
                S_OK
            }
            1 => {
                unsafe { *out = 0 };
                S_OK
            }
            _ => {
                unsafe { *out = this };
                E_FAIL
            }
        }
    }

    unsafe extern "system" fn fake_get_pair(this: usize, scale: u32, out: *mut [u32; 2]) -> i32 {
        if scale == 0 {
            return E_INVALIDARG;
        }
        let obj = unsafe { &*(this as *const FakeObj) };
        let tag = obj.tag.load(Ordering::Relaxed);
        unsafe { *out = [scale, scale * 2 + tag] };
        S_OK
    }

    unsafe extern "system" fn fake_get_sret(this: usize, out: *mut [u32; 2]) -> *mut [u32; 2] {
        let obj = unsafe { &*(this as *const FakeObj) };
        unsafe { *out = [0x1234, obj.tag.load(Ordering::Relaxed)] };
        out
    }

    static FAKE_VTBL: FakeVtbl = FakeVtbl {
        query_interface: fake_qi,
        add_ref: fake_add_ref,
        release: fake_release,
        add_pair: fake_add_pair,
        set_tag: fake_set_tag,
        get_child: fake_get_child,
        get_pair: fake_get_pair,
        get_sret: fake_get_sret,
    };

    fn make_fake() -> Box<FakeObj> {
        Box::new(FakeObj {
            vtbl: &FAKE_VTBL,
            refs: AtomicU32::new(1),
            tag: AtomicU32::new(0),
        })
    }

    #[test]
    fn com_interfaces_and_slot_ext_bind_iid_and_slots() {
        assert_eq!(IFakeCom::IID, TEST_IID);
        let obj = make_fake();
        let raw = (&*obj as *const FakeObj) as usize;
        let ptr = unsafe { ComPtr::<IFakeCom>::from_borrowed(raw) }.unwrap();
        assert_eq!(ptr.add_pair_slot(), fake_add_pair as *const () as usize);
        assert_eq!(ptr.set_tag_slot(), fake_set_tag as *const () as usize);
        drop(ptr);
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn com_call_dispatches_value_and_void_slots() {
        let obj = make_fake();
        let raw = (&*obj as *const FakeObj) as usize;
        assert_eq!(com_call!(raw, 3, (10 => u32, 20 => u32) -> u32), 30);
        com_call!(raw, 4, (7 => u32));
        assert_eq!(com_call!(raw, 3, (10 => u32, 20 => u32) -> u32), 37);
    }

    #[test]
    fn com_call_ptr_opt_and_res_handle_ok_null_and_err() {
        let obj = make_fake();
        let raw = (&*obj as *const FakeObj) as usize;

        // S_OK with non-null out pointer returns ComPtr and releases on drop.
        let child_opt: Option<ComPtr<IFakeCom>> = com_call_ptr_opt!(raw, 5, (0 => i32));
        let child_opt = child_opt.expect("S_OK with non-null pointer");
        assert_eq!(child_opt.as_raw(), raw);
        assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
        drop(child_opt);
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);

        let child_res: Result<ComPtr<IFakeCom>, i32> = com_call_ptr_res!(raw, 5, (0 => i32));
        let child_res = child_res.expect("S_OK with non-null pointer");
        assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
        drop(child_res);
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);

        // S_OK with null out pointer yields None / Err(S_OK).
        let null_opt: Option<ComPtr<IFakeCom>> = com_call_ptr_opt!(raw, 5, (1 => i32));
        assert!(null_opt.is_none());
        let null_res: Result<ComPtr<IFakeCom>, i32> = com_call_ptr_res!(raw, 5, (1 => i32));
        assert!(matches!(null_res, Err(S_OK)));

        // Negative HRESULT ignores out pointer and yields None / Err(E_FAIL) without releasing.
        let err_opt: Option<ComPtr<IFakeCom>> = com_call_ptr_opt!(raw, 5, (-1 => i32));
        assert!(err_opt.is_none());
        let err_res: Result<ComPtr<IFakeCom>, i32> = com_call_ptr_res!(raw, 5, (-1 => i32));
        assert!(matches!(err_res, Err(E_FAIL)));
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn com_call_out_and_sret_populate_outputs_and_propagate_hr() {
        let obj = make_fake();
        let raw = (&*obj as *const FakeObj) as usize;
        com_call!(raw, 4, (5 => u32));

        assert_eq!(
            com_call_out_res!(raw, 6, (3 => u32) => [u32; 2]),
            Ok([3, 11])
        );
        assert_eq!(
            com_call_out_res!(raw, 6, (0 => u32) => [u32; 2]),
            Err(E_INVALIDARG)
        );
        assert_eq!(
            com_call_out_opt!(raw, 6, (4 => u32) => [u32; 2]),
            Some([4, 13])
        );
        assert_eq!(com_call_out_opt!(raw, 6, (0 => u32) => [u32; 2]), None);
        assert_eq!(com_call_sret!(raw, 7 => [u32; 2]), [0x1234, 5]);
    }

    #[test]
    fn iid_unwrapped_object_matches_reshade_guid() {
        let g = super::IID_UNWRAPPED_OBJECT;
        assert_eq!(
            (g.0, g.1, g.2, g.3),
            (
                0x7F2C9A11,
                0x3B4E,
                0x4D6A,
                [0x81, 0x2F, 0x5E, 0x9C, 0xD3, 0x7A, 0x1B, 0x42],
            )
        );
    }

    #[test]
    fn unwrap_reshade_handles_null_proxy_and_non_proxy() {
        const E_NOINTERFACE: i32 = -2147467262; // 0x80004002

        #[repr(C)]
        struct ProxyVtbl {
            query_interface:
                unsafe extern "system" fn(usize, *const super::Guid, *mut usize) -> i32,
            add_ref: unsafe extern "system" fn(usize) -> u32,
            release: unsafe extern "system" fn(usize) -> u32,
        }

        #[repr(C)]
        struct ProxyObj {
            vtbl: *const ProxyVtbl,
            refs: AtomicU32,
            inner: usize,
        }

        unsafe extern "system" fn proxy_qi(
            this: usize,
            iid: *const super::Guid,
            out: *mut usize,
        ) -> i32 {
            let proxy = unsafe { &*(this as *const ProxyObj) };
            let got = unsafe { &*iid };
            let want = super::IID_UNWRAPPED_OBJECT;
            if (got.0, got.1, got.2, got.3) == (want.0, want.1, want.2, want.3) {
                unsafe { fake_add_ref(proxy.inner) };
                unsafe { *out = proxy.inner };
                S_OK
            } else {
                if !out.is_null() {
                    unsafe { *out = 0 };
                }
                E_NOINTERFACE
            }
        }

        unsafe extern "system" fn proxy_add_ref(this: usize) -> u32 {
            let proxy = unsafe { &*(this as *const ProxyObj) };
            proxy.refs.fetch_add(1, Ordering::Relaxed) + 1
        }

        unsafe extern "system" fn proxy_release(this: usize) -> u32 {
            let proxy = unsafe { &*(this as *const ProxyObj) };
            proxy.refs.fetch_sub(1, Ordering::Relaxed).saturating_sub(1)
        }

        static PROXY_VTBL: ProxyVtbl = ProxyVtbl {
            query_interface: proxy_qi,
            add_ref: proxy_add_ref,
            release: proxy_release,
        };

        // Null pointer returns None without dereferencing.
        assert!(unsafe { super::unwrap_reshade::<IFakeCom>(0) }.is_none());

        // Non-proxy object (QI fails) returns None without altering refcount.
        let inner = make_fake();
        let inner_raw = (&*inner as *const FakeObj) as usize;
        assert!(unsafe { super::unwrap_reshade::<IFakeCom>(inner_raw) }.is_none());
        assert_eq!(inner.refs.load(Ordering::Relaxed), 1);

        // ReShade proxy returns AddRef'd inner pointer and releases it on drop.
        let proxy = Box::new(ProxyObj {
            vtbl: &PROXY_VTBL,
            refs: AtomicU32::new(1),
            inner: inner_raw,
        });
        let proxy_raw = (&*proxy as *const ProxyObj) as usize;
        let unwrapped = unsafe { super::unwrap_reshade::<IFakeCom>(proxy_raw) }
            .expect("proxy unwraps to inner COM object");
        assert_eq!(unwrapped.as_raw(), inner_raw);
        assert_eq!(inner.refs.load(Ordering::Relaxed), 2);
        assert_eq!(proxy.refs.load(Ordering::Relaxed), 1);
        drop(unwrapped);
        assert_eq!(inner.refs.load(Ordering::Relaxed), 1);
        assert_eq!(proxy.refs.load(Ordering::Relaxed), 1);
    }
}
