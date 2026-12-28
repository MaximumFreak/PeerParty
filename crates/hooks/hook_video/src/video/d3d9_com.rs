//! Typed Direct3D 9 (and D3D9On12 / DXGI interop) COM interface markers and vtable
//! extension traits backed by [`peerparty_base::com::ComPtr`] / [`peerparty_base::com::ComRef`].
//!
//! Only the interfaces and vtable slots actually called by `d3d9.rs` and `d3d9capture.rs`
//! are declared here so non-test builds stay warning-free under `-D dead_code`.

use peerparty_base::com::{ComPtr, Guid};

use super::super::capture::ResourceDesc;
#[cfg(test)]
use super::super::com::com_call_ptr_res;
use super::super::com::{
    self, LockedRect, com_call, com_call_out_opt, com_call_ptr_opt, com_call_sret, com_interfaces,
};
use super::d3d9_types::PresentParameters;

#[cfg(test)]
use peerparty_base::com::d3d11::ID3D11Texture2D;
#[cfg(test)]
use windows_sys::Win32::Foundation::HANDLE;

/// `D3DDEVICE_CREATION_PARAMETERS`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct CreationParameters {
    pub adapter: u32,
    _dev_type: u32,
    pub focus_window: usize,
    _behavior: u32,
}

/// `D3DSURFACE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct SurfaceDesc {
    _format: u32,
    _kind: u32,
    _usage: u32,
    _pool: u32,
    _multisample: u32,
    _quality: u32,
    pub width: u32,
    pub height: u32,
}

/// `D3DVIEWPORT9`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Viewport9 {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub min_z: f32,
    pub max_z: f32,
}

// --- Interface marker types ---

com_interfaces! {
    pub(super) struct IDirect3D9;
    pub(super) struct IDirect3D9Ex = Guid(
        0x02177241,
        0x69fc,
        0x400c,
        [0x8f, 0xf1, 0x93, 0xa4, 0x4d, 0xf6, 0x86, 0x1d],
    );
    pub(super) struct IDirect3DDevice9;
    pub(super) struct IDirect3DDevice9Ex = Guid(
        0xb18b10ce,
        0x2649,
        0x405a,
        [0x87, 0x0f, 0x95, 0xf7, 0x77, 0xd4, 0x31, 0x3a],
    );
    pub(super) struct IDirect3DSwapChain9;
    pub(super) struct IDirect3DSurface9;
    pub(super) struct IDirect3DTexture9;
    pub(super) struct IDirect3DStateBlock9;
    pub(super) struct IDirect3DQuery9;
    pub(super) struct IDirect3DDevice9On12 = Guid(
        0xe7fda234,
        0xb589,
        0x4049,
        [0x94, 0x0d, 0x88, 0x78, 0x97, 0x75, 0x31, 0xc8],
    );
    pub(super) struct ID3D12Device;
    pub(super) struct ID3D12CommandQueue;
    pub(super) struct ID3D12Resource;
    pub(super) struct IDXGIResource = Guid(
        0x035f3ab4,
        0x482e,
        0x4e50,
        [0xb4, 0x1f, 0x8a, 0x7f, 0x8b, 0xd8, 0x96, 0x0b],
    );
    #[cfg(test)]
    pub(super) struct ID3D11Device1 = Guid(
        0xa04bfb29,
        0x08ef,
        0x43d6,
        [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86],
    );
}

// --- IDirect3D9 ---

pub(super) trait Direct3D9Ext {
    fn create_device(
        &self,
        adapter: u32,
        device_type: u32,
        focus_window: usize,
        behavior_flags: u32,
        pp: &PresentParameters,
    ) -> Option<ComPtr<IDirect3DDevice9>>;
}

impl Direct3D9Ext for ComPtr<IDirect3D9> {
    /// `IDirect3D9::CreateDevice` (slot 16).
    #[inline]
    fn create_device(
        &self,
        adapter: u32,
        device_type: u32,
        focus_window: usize,
        behavior_flags: u32,
        pp: &PresentParameters,
    ) -> Option<ComPtr<IDirect3DDevice9>> {
        com_call_ptr_opt!(
            self.as_raw(),
            16,
            (
                adapter => u32,
                device_type => u32,
                focus_window => usize,
                behavior_flags => u32,
                pp => *const PresentParameters,
            )
        )
    }
}

// --- IDirect3D9Ex ---

pub(super) trait Direct3D9ExExt {
    fn create_device_ex(
        &self,
        adapter: u32,
        device_type: u32,
        focus_window: usize,
        behavior_flags: u32,
        pp: &PresentParameters,
        fullscreen_display_mode: usize,
    ) -> Option<ComPtr<IDirect3DDevice9>>;

    fn get_adapter_luid(&self, adapter: u32) -> Option<(u32, i32)>;
}

impl Direct3D9ExExt for ComPtr<IDirect3D9Ex> {
    /// `IDirect3D9Ex::CreateDeviceEx` (slot 20).
    #[inline]
    fn create_device_ex(
        &self,
        adapter: u32,
        device_type: u32,
        focus_window: usize,
        behavior_flags: u32,
        pp: &PresentParameters,
        fullscreen_display_mode: usize,
    ) -> Option<ComPtr<IDirect3DDevice9>> {
        com_call_ptr_opt!(
            self.as_raw(),
            20,
            (
                adapter => u32,
                device_type => u32,
                focus_window => usize,
                behavior_flags => u32,
                pp => *const PresentParameters,
                fullscreen_display_mode => usize,
            )
        )
    }

    /// `IDirect3D9Ex::GetAdapterLUID` (slot 21).
    #[inline]
    fn get_adapter_luid(&self, adapter: u32) -> Option<(u32, i32)> {
        com_call_out_opt!(self.as_raw(), 21, (adapter => u32) => [u32; 2])
            .map(|luid| (luid[0], luid[1] as i32))
    }
}

// --- IDirect3DDevice9 ---

pub(super) trait Direct3DDevice9Ext {
    fn get_direct3d(&self) -> Option<ComPtr<IDirect3D9>>;
    fn get_creation_parameters(&self) -> Option<CreationParameters>;
    fn get_swap_chain(&self, swap_chain: u32) -> Option<ComPtr<IDirect3DSwapChain9>>;
    fn get_back_buffer(
        &self,
        swap_chain: u32,
        back_buffer: u32,
        kind: u32,
    ) -> Option<ComPtr<IDirect3DSurface9>>;
    fn create_texture(
        &self,
        size: (u32, u32),
        levels: u32,
        usage: u32,
        format: u32,
        pool: u32,
        shared_handle: Option<&mut usize>,
    ) -> Option<ComPtr<IDirect3DTexture9>>;
    fn create_render_target(
        &self,
        width: u32,
        height: u32,
        format: u32,
    ) -> Option<ComPtr<IDirect3DSurface9>>;
    fn get_render_target_data(
        &self,
        render_target: &ComPtr<IDirect3DSurface9>,
        dest_surface: &ComPtr<IDirect3DSurface9>,
    ) -> i32;
    fn stretch_rect(
        &self,
        src: &ComPtr<IDirect3DSurface9>,
        dst: &ComPtr<IDirect3DSurface9>,
        filter: u32,
    ) -> i32;
    #[cfg(test)]
    fn color_fill(&self, surface: &ComPtr<IDirect3DSurface9>, color: u32) -> i32;
    fn create_offscreen_plain_surface(
        &self,
        width: u32,
        height: u32,
        format: u32,
        pool: u32,
    ) -> Option<ComPtr<IDirect3DSurface9>>;
    fn set_render_target(&self, index: u32, surface: &ComPtr<IDirect3DSurface9>) -> i32;
    fn get_render_target(&self, index: u32) -> Option<ComPtr<IDirect3DSurface9>>;
    fn begin_scene(&self) -> i32;
    fn end_scene(&self) -> i32;
    fn set_viewport(&self, viewport: &Viewport9) -> i32;
    fn set_render_state(&self, state: u32, value: u32) -> i32;
    fn create_state_block(&self, sb_type: u32) -> Option<ComPtr<IDirect3DStateBlock9>>;
    fn set_texture(&self, stage: u32, texture: &ComPtr<IDirect3DTexture9>) -> i32;
    fn set_texture_stage_state(&self, stage: u32, kind: u32, value: u32) -> i32;
    fn set_sampler_state(&self, sampler: u32, kind: u32, value: u32) -> i32;
    fn draw_primitive_up(
        &self,
        primitive_type: u32,
        primitive_count: u32,
        vertices: &[[f32; 6]],
        stride: u32,
    ) -> i32;
    fn set_fvf(&self, fvf: u32) -> i32;
    fn clear_vertex_shader(&self) -> i32;
    fn clear_pixel_shader(&self) -> i32;
    fn create_query(&self, query_type: u32) -> Option<ComPtr<IDirect3DQuery9>>;
}

impl Direct3DDevice9Ext for ComPtr<IDirect3DDevice9> {
    /// `IDirect3DDevice9::GetDirect3D` (slot 6).
    #[inline]
    fn get_direct3d(&self) -> Option<ComPtr<IDirect3D9>> {
        com_call_ptr_opt!(self.as_raw(), 6, ())
    }

    /// `IDirect3DDevice9::GetCreationParameters` (slot 9).
    #[inline]
    fn get_creation_parameters(&self) -> Option<CreationParameters> {
        com_call_out_opt!(self.as_raw(), 9, () => CreationParameters)
    }

    /// `IDirect3DDevice9::GetSwapChain` (slot 14).
    #[inline]
    fn get_swap_chain(&self, swap_chain: u32) -> Option<ComPtr<IDirect3DSwapChain9>> {
        com_call_ptr_opt!(self.as_raw(), 14, (swap_chain => u32))
    }

    /// `IDirect3DDevice9::GetBackBuffer` (slot 18).
    #[inline]
    fn get_back_buffer(
        &self,
        swap_chain: u32,
        back_buffer: u32,
        kind: u32,
    ) -> Option<ComPtr<IDirect3DSurface9>> {
        com_call_ptr_opt!(self.as_raw(), 18, (swap_chain => u32, back_buffer => u32, kind => u32))
    }

    /// `IDirect3DDevice9::CreateTexture` (slot 23).
    #[inline]
    fn create_texture(
        &self,
        (width, height): (u32, u32),
        levels: u32,
        usage: u32,
        format: u32,
        pool: u32,
        shared_handle: Option<&mut usize>,
    ) -> Option<ComPtr<IDirect3DTexture9>> {
        let mut out = 0usize;
        let handle_ptr = shared_handle.map_or(std::ptr::null_mut(), |h| h as *mut usize);
        let hr = com_call!(
            self.as_raw(),
            23,
            (
                width => u32,
                height => u32,
                levels => u32,
                usage => u32,
                format => u32,
                pool => u32,
                &mut out => *mut usize,
                handle_ptr => *mut usize,
            ) -> i32
        );
        if hr < 0 {
            return None;
        }
        // SAFETY: The D3D9 factory method succeeded and returned an owned COM interface pointer.
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDirect3DDevice9::CreateRenderTarget` (slot 28): non-multisampled, non-lockable.
    #[inline]
    fn create_render_target(
        &self,
        width: u32,
        height: u32,
        format: u32,
    ) -> Option<ComPtr<IDirect3DSurface9>> {
        let mut out = 0usize;
        let hr = com_call!(
            self.as_raw(),
            28,
            (
                width => u32,
                height => u32,
                format => u32,
                0 => u32,
                0 => u32,
                0 => i32,
                &mut out => *mut usize,
                0 => usize,
            ) -> i32
        );
        if hr < 0 {
            return None;
        }
        // SAFETY: The D3D9 factory method succeeded and returned an owned COM interface pointer.
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDirect3DDevice9::GetRenderTargetData` (slot 32).
    #[inline]
    fn get_render_target_data(
        &self,
        render_target: &ComPtr<IDirect3DSurface9>,
        dest_surface: &ComPtr<IDirect3DSurface9>,
    ) -> i32 {
        com_call!(self.as_raw(), 32, (render_target.as_raw() => usize, dest_surface.as_raw() => usize) -> i32)
    }

    /// `IDirect3DDevice9::StretchRect` (slot 34) over the full surface.
    #[inline]
    fn stretch_rect(
        &self,
        src: &ComPtr<IDirect3DSurface9>,
        dst: &ComPtr<IDirect3DSurface9>,
        filter: u32,
    ) -> i32 {
        com_call!(self.as_raw(), 34, (src.as_raw() => usize, 0 => usize, dst.as_raw() => usize, 0 => usize, filter => u32) -> i32)
    }

    /// `IDirect3DDevice9::ColorFill` (slot 35) over the full surface.
    #[cfg(test)]
    #[inline]
    fn color_fill(&self, surface: &ComPtr<IDirect3DSurface9>, color: u32) -> i32 {
        com_call!(self.as_raw(), 35, (surface.as_raw() => usize, 0 => usize, color => u32) -> i32)
    }

    /// `IDirect3DDevice9::CreateOffscreenPlainSurface` (slot 36).
    #[inline]
    fn create_offscreen_plain_surface(
        &self,
        width: u32,
        height: u32,
        format: u32,
        pool: u32,
    ) -> Option<ComPtr<IDirect3DSurface9>> {
        let mut out = 0usize;
        let hr = com_call!(
            self.as_raw(),
            36,
            (width => u32, height => u32, format => u32, pool => u32, &mut out => *mut usize, 0 => usize) -> i32
        );
        if hr < 0 {
            return None;
        }
        // SAFETY: The D3D9 factory method succeeded and returned an owned COM interface pointer.
        unsafe { ComPtr::from_raw(out) }
    }

    /// `IDirect3DDevice9::SetRenderTarget` (slot 37).
    #[inline]
    fn set_render_target(&self, index: u32, surface: &ComPtr<IDirect3DSurface9>) -> i32 {
        com_call!(self.as_raw(), 37, (index => u32, surface.as_raw() => usize) -> i32)
    }

    /// `IDirect3DDevice9::GetRenderTarget` (slot 38).
    #[inline]
    fn get_render_target(&self, index: u32) -> Option<ComPtr<IDirect3DSurface9>> {
        com_call_ptr_opt!(self.as_raw(), 38, (index => u32))
    }

    /// `IDirect3DDevice9::BeginScene` (slot 41).
    #[inline]
    fn begin_scene(&self) -> i32 {
        com_call!(self.as_raw(), 41, () -> i32)
    }

    /// `IDirect3DDevice9::EndScene` (slot 42).
    #[inline]
    fn end_scene(&self) -> i32 {
        com_call!(self.as_raw(), 42, () -> i32)
    }

    /// `IDirect3DDevice9::SetViewport` (slot 47).
    #[inline]
    fn set_viewport(&self, viewport: &Viewport9) -> i32 {
        com_call!(self.as_raw(), 47, (viewport => *const Viewport9) -> i32)
    }

    /// `IDirect3DDevice9::SetRenderState` (slot 57).
    #[inline]
    fn set_render_state(&self, state: u32, value: u32) -> i32 {
        com_call!(self.as_raw(), 57, (state => u32, value => u32) -> i32)
    }

    /// `IDirect3DDevice9::CreateStateBlock` (slot 59).
    #[inline]
    fn create_state_block(&self, sb_type: u32) -> Option<ComPtr<IDirect3DStateBlock9>> {
        com_call_ptr_opt!(self.as_raw(), 59, (sb_type => u32))
    }

    /// `IDirect3DDevice9::SetTexture` (slot 65).
    #[inline]
    fn set_texture(&self, stage: u32, texture: &ComPtr<IDirect3DTexture9>) -> i32 {
        com_call!(self.as_raw(), 65, (stage => u32, texture.as_raw() => usize) -> i32)
    }

    /// `IDirect3DDevice9::SetTextureStageState` (slot 67).
    #[inline]
    fn set_texture_stage_state(&self, stage: u32, kind: u32, value: u32) -> i32 {
        com_call!(self.as_raw(), 67, (stage => u32, kind => u32, value => u32) -> i32)
    }

    /// `IDirect3DDevice9::SetSamplerState` (slot 69).
    #[inline]
    fn set_sampler_state(&self, sampler: u32, kind: u32, value: u32) -> i32 {
        com_call!(self.as_raw(), 69, (sampler => u32, kind => u32, value => u32) -> i32)
    }

    /// `IDirect3DDevice9::DrawPrimitiveUP` (slot 83).
    #[inline]
    fn draw_primitive_up(
        &self,
        primitive_type: u32,
        primitive_count: u32,
        vertices: &[[f32; 6]],
        stride: u32,
    ) -> i32 {
        com_call!(
            self.as_raw(),
            83,
            (primitive_type => u32, primitive_count => u32, vertices.as_ptr() => *const [f32; 6], stride => u32) -> i32
        )
    }

    /// `IDirect3DDevice9::SetFVF` (slot 89).
    #[inline]
    fn set_fvf(&self, fvf: u32) -> i32 {
        com_call!(self.as_raw(), 89, (fvf => u32) -> i32)
    }

    /// `IDirect3DDevice9::SetVertexShader(NULL)` (slot 92).
    #[inline]
    fn clear_vertex_shader(&self) -> i32 {
        com_call!(self.as_raw(), 92, (0 => usize) -> i32)
    }

    /// `IDirect3DDevice9::SetPixelShader(NULL)` (slot 107).
    #[inline]
    fn clear_pixel_shader(&self) -> i32 {
        com_call!(self.as_raw(), 107, (0 => usize) -> i32)
    }

    /// `IDirect3DDevice9::CreateQuery` (slot 118).
    #[inline]
    fn create_query(&self, query_type: u32) -> Option<ComPtr<IDirect3DQuery9>> {
        com_call_ptr_opt!(self.as_raw(), 118, (query_type => u32))
    }
}

// --- IDirect3DSwapChain9 ---

pub(super) trait Direct3DSwapChain9Ext {
    fn get_back_buffer(&self, back_buffer: u32, kind: u32) -> Option<ComPtr<IDirect3DSurface9>>;
    fn get_device(&self) -> Option<ComPtr<IDirect3DDevice9>>;
}

impl Direct3DSwapChain9Ext for ComPtr<IDirect3DSwapChain9> {
    /// `IDirect3DSwapChain9::GetBackBuffer` (slot 5).
    #[inline]
    fn get_back_buffer(&self, back_buffer: u32, kind: u32) -> Option<ComPtr<IDirect3DSurface9>> {
        com_call_ptr_opt!(self.as_raw(), 5, (back_buffer => u32, kind => u32))
    }

    /// `IDirect3DSwapChain9::GetDevice` (slot 8).
    #[inline]
    fn get_device(&self) -> Option<ComPtr<IDirect3DDevice9>> {
        com_call_ptr_opt!(self.as_raw(), 8, ())
    }
}

// --- IDirect3DSurface9 ---

pub(super) trait Direct3DSurface9Ext {
    fn get_desc(&self) -> Option<SurfaceDesc>;
    fn lock_rect(&self, flags: u32) -> Option<LockedRect>;
    fn unlock_rect(&self) -> i32;
}

impl Direct3DSurface9Ext for ComPtr<IDirect3DSurface9> {
    /// `IDirect3DSurface9::GetDesc` (slot 12).
    #[inline]
    fn get_desc(&self) -> Option<SurfaceDesc> {
        com_call_out_opt!(self.as_raw(), 12, () => SurfaceDesc)
    }

    /// `IDirect3DSurface9::LockRect` (slot 13) over the full surface.
    #[inline]
    fn lock_rect(&self, flags: u32) -> Option<LockedRect> {
        let mut lr = LockedRect {
            pitch: 0,
            bits: std::ptr::null_mut(),
        };
        let hr = com_call!(self.as_raw(), 13, (&mut lr => *mut LockedRect, 0 => usize, flags => u32) -> i32);
        (hr >= 0).then_some(lr)
    }

    /// `IDirect3DSurface9::UnlockRect` (slot 14).
    #[inline]
    fn unlock_rect(&self) -> i32 {
        com_call!(self.as_raw(), 14, () -> i32)
    }
}

// --- IDirect3DTexture9 ---

pub(super) trait Direct3DTexture9Ext {
    fn get_surface_level(&self, level: u32) -> Option<ComPtr<IDirect3DSurface9>>;
    fn lock_rect(&self, level: u32, flags: u32) -> Option<LockedRect>;
    fn unlock_rect(&self, level: u32) -> i32;
}

impl Direct3DTexture9Ext for ComPtr<IDirect3DTexture9> {
    /// `IDirect3DTexture9::GetSurfaceLevel` (slot 18).
    #[inline]
    fn get_surface_level(&self, level: u32) -> Option<ComPtr<IDirect3DSurface9>> {
        com_call_ptr_opt!(self.as_raw(), 18, (level => u32))
    }

    /// `IDirect3DTexture9::LockRect` (slot 19) over the full level.
    #[inline]
    fn lock_rect(&self, level: u32, flags: u32) -> Option<LockedRect> {
        let mut lr = LockedRect {
            pitch: 0,
            bits: std::ptr::null_mut(),
        };
        let hr = com_call!(
            self.as_raw(),
            19,
            (level => u32, &mut lr => *mut LockedRect, 0 => usize, flags => u32) -> i32
        );
        (hr >= 0).then_some(lr)
    }

    /// `IDirect3DTexture9::UnlockRect` (slot 20).
    #[inline]
    fn unlock_rect(&self, level: u32) -> i32 {
        com_call!(self.as_raw(), 20, (level => u32) -> i32)
    }
}

// --- IDirect3DStateBlock9 ---

pub(super) trait Direct3DStateBlock9Ext {
    fn capture(&self) -> i32;
    fn apply(&self) -> i32;
}

impl Direct3DStateBlock9Ext for ComPtr<IDirect3DStateBlock9> {
    /// `IDirect3DStateBlock9::Capture` (slot 4).
    #[inline]
    fn capture(&self) -> i32 {
        com_call!(self.as_raw(), 4, () -> i32)
    }

    /// `IDirect3DStateBlock9::Apply` (slot 5).
    #[inline]
    fn apply(&self) -> i32 {
        com_call!(self.as_raw(), 5, () -> i32)
    }
}

// --- IDirect3DQuery9 ---

pub(super) trait Direct3DQuery9Ext {
    fn issue(&self, flags: u32) -> i32;
    fn get_data(&self, data: Option<&mut i32>, flags: u32) -> i32;
}

impl Direct3DQuery9Ext for ComPtr<IDirect3DQuery9> {
    /// `IDirect3DQuery9::Issue` (slot 6).
    #[inline]
    fn issue(&self, flags: u32) -> i32 {
        com_call!(self.as_raw(), 6, (flags => u32) -> i32)
    }

    /// `IDirect3DQuery9::GetData` (slot 7).
    #[inline]
    fn get_data(&self, data: Option<&mut i32>, flags: u32) -> i32 {
        let (ptr, size) = match data {
            Some(d) => (d as *mut i32, std::mem::size_of::<i32>() as u32),
            None => (std::ptr::null_mut(), 0),
        };
        com_call!(self.as_raw(), 7, (ptr => *mut i32, size => u32, flags => u32) -> i32)
    }
}

// --- IDirect3DDevice9On12 / D3D12 interop ---

pub(super) trait Direct3DDevice9On12Ext {
    fn get_d3d12_device(&self) -> Option<ComPtr<ID3D12Device>>;
    fn unwrap_underlying_resource(
        &self,
        resource: &ComPtr<IDirect3DSurface9>,
        command_queue: &ComPtr<ID3D12CommandQueue>,
    ) -> Option<ComPtr<ID3D12Resource>>;
    fn return_underlying_resource(
        &self,
        resource: &ComPtr<IDirect3DSurface9>,
        fence: Option<(u64, usize)>,
    ) -> i32;
}

impl Direct3DDevice9On12Ext for ComPtr<IDirect3DDevice9On12> {
    /// `IDirect3DDevice9On12::GetD3D12Device` (slot 3).
    #[inline]
    fn get_d3d12_device(&self) -> Option<ComPtr<ID3D12Device>> {
        com_call_ptr_opt!(self.as_raw(), 3, (&com::IID_ID3D12DEVICE => *const com::Guid))
    }

    /// `IDirect3DDevice9On12::UnwrapUnderlyingResource` (slot 4).
    #[inline]
    fn unwrap_underlying_resource(
        &self,
        resource: &ComPtr<IDirect3DSurface9>,
        command_queue: &ComPtr<ID3D12CommandQueue>,
    ) -> Option<ComPtr<ID3D12Resource>> {
        com_call_ptr_opt!(
            self.as_raw(),
            4,
            (
                resource.as_raw() => usize,
                command_queue.as_raw() => usize,
                &com::IID_ID3D12RESOURCE => *const com::Guid,
            )
        )
    }

    /// `IDirect3DDevice9On12::ReturnUnderlyingResource` (slot 5).
    #[inline]
    fn return_underlying_resource(
        &self,
        resource: &ComPtr<IDirect3DSurface9>,
        fence: Option<(u64, usize)>,
    ) -> i32 {
        match fence {
            Some((val, fence_ptr)) => com_call!(
                self.as_raw(),
                5,
                (resource.as_raw() => usize, 1 => u32, &val => *const u64, &fence_ptr => *const usize) -> i32
            ),
            None => com_call!(
                self.as_raw(),
                5,
                (
                    resource.as_raw() => usize,
                    0 => u32,
                    std::ptr::null() => *const u64,
                    std::ptr::null() => *const usize,
                ) -> i32
            ),
        }
    }
}

pub(super) trait D3D12DeviceExt {
    fn create_command_queue(&self, desc: &[u32; 4]) -> Option<ComPtr<ID3D12CommandQueue>>;
}

impl D3D12DeviceExt for ComPtr<ID3D12Device> {
    /// `ID3D12Device::CreateCommandQueue` (slot 8).
    #[inline]
    fn create_command_queue(&self, desc: &[u32; 4]) -> Option<ComPtr<ID3D12CommandQueue>> {
        com_call_ptr_opt!(
            self.as_raw(),
            8,
            (desc.as_ptr() => *const u32, &com::IID_ID3D12COMMANDQUEUE => *const com::Guid)
        )
    }
}

pub(super) trait D3D12ResourceExt {
    fn get_desc(&self) -> ResourceDesc;
}

impl D3D12ResourceExt for ComPtr<ID3D12Resource> {
    /// `ID3D12Resource::GetDesc` (slot 10).
    #[inline]
    fn get_desc(&self) -> ResourceDesc {
        com_call_sret!(self.as_raw(), 10 => ResourceDesc)
    }
}

// --- IDXGIResource ---

pub(super) trait DxgiResourceExt {
    fn get_shared_handle(&self) -> Option<usize>;
}

impl DxgiResourceExt for ComPtr<IDXGIResource> {
    /// `IDXGIResource::GetSharedHandle` (slot 8).
    #[inline]
    fn get_shared_handle(&self) -> Option<usize> {
        com_call_out_opt!(self.as_raw(), 8, () => usize).filter(|&h| h != 0)
    }
}

/// Gets back buffer 0 from a secondary swap chain (`IDirect3DSwapChain9::GetBackBuffer`,
/// slot 5) when presenting through one, else from the device's implicit swap chain 0.
pub(super) fn back_buffer(
    device: &ComPtr<IDirect3DDevice9>,
    secondary: Option<&ComPtr<IDirect3DSwapChain9>>,
) -> Option<ComPtr<IDirect3DSurface9>> {
    if let Some(sc) = secondary
        && let Some(back) = sc.get_back_buffer(0, 0)
    {
        return Some(back);
    }
    device.get_back_buffer(0, 0, 0)
}

// --- ID3D11Device1 (test-only shared handle verification) ---

#[cfg(test)]
pub(super) trait D3D11Device1Ext {
    fn open_shared_resource_1(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Texture2D>, i32>;
}

#[cfg(test)]
impl D3D11Device1Ext for ComPtr<ID3D11Device1> {
    /// `ID3D11Device1::OpenSharedResource1` (slot 48).
    #[inline]
    fn open_shared_resource_1(&self, handle: HANDLE) -> Result<ComPtr<ID3D11Texture2D>, i32> {
        com_call_ptr_res!(
            self.as_raw(),
            48,
            (handle => HANDLE, &com::IID_ID3D11TEXTURE2D => *const com::Guid)
        )
    }
}
