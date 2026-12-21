//! `ID3D11DeviceContext` and `ID3D11DeviceContext4` COM interface wrappers.

use std::ffi::c_void;

use super::{
    ComInterface, ComPtr, ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilState,
    ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence, ID3D11InputLayout, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, MappedSubresource,
};

// --- ID3D11DeviceContext ---

impl ComPtr<ID3D11DeviceContext> {
    /// `ID3D11DeviceContext::VSSetConstantBuffers` (slot 7) for a single slot.
    #[inline]
    pub fn vs_set_constant_buffer(&self, slot: u32, buffer: &ComPtr<ID3D11Buffer>) {
        let raw = buffer.as_raw();
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 7 is `VSSetConstantBuffers`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 8 is `PSSetShaderResources`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *const usize) -> () =
                std::mem::transmute(self.vtable_slot(8));
            f(self.as_raw(), slot, 1, &raw);
        }
    }

    /// `ID3D11DeviceContext::PSSetShader` (slot 9).
    #[inline]
    pub fn ps_set_shader(&self, shader: &ComPtr<ID3D11PixelShader>) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 9 is `PSSetShader`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 10 is `PSSetSamplers`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *const usize) -> () =
                std::mem::transmute(self.vtable_slot(10));
            f(self.as_raw(), slot, 1, &raw);
        }
    }

    /// `ID3D11DeviceContext::VSSetShader` (slot 11).
    #[inline]
    pub fn vs_set_shader(&self, shader: &ComPtr<ID3D11VertexShader>) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 11 is `VSSetShader`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(11));
            f(self.as_raw(), shader.as_raw(), 0, 0);
        }
    }

    /// `ID3D11DeviceContext::DrawIndexed` (slot 12).
    #[inline]
    pub fn draw_indexed(&self, index_count: u32, start_index: u32, base_vertex: i32) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 12 is `DrawIndexed`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 14 is `Map`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 15 is `Unmap`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 16 is `PSSetConstantBuffers`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32, *const usize) -> () =
                std::mem::transmute(self.vtable_slot(16));
            f(self.as_raw(), slot, 1, &raw);
        }
    }

    /// `ID3D11DeviceContext::IASetInputLayout` (slot 17).
    #[inline]
    pub fn ia_set_input_layout(&self, layout: &ComPtr<ID3D11InputLayout>) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 17 is `IASetInputLayout`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(17));
            f(self.as_raw(), layout.as_raw());
        }
    }

    /// `ID3D11DeviceContext::IASetInputLayout(NULL)` (slot 17).
    #[inline]
    pub fn ia_clear_input_layout(&self) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 17 is `IASetInputLayout`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 18 is `IASetVertexBuffers`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 19 is `IASetIndexBuffer`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u32, u32) -> () =
                std::mem::transmute(self.vtable_slot(19));
            f(self.as_raw(), buffer.as_raw(), format, offset);
        }
    }

    /// `ID3D11DeviceContext::GSSetShader(NULL, NULL, 0)` (slot 23).
    #[inline]
    pub fn gs_clear_shader(&self) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 19 is `IASetIndexBuffer`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(23));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    /// `ID3D11DeviceContext::IASetPrimitiveTopology` (slot 24).
    #[inline]
    pub fn ia_set_primitive_topology(&self, topology: u32) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 24 is `IASetPrimitiveTopology`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 33 is `OMSetRenderTargets`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 35 is `OMSetBlendState`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 36 is `OMSetDepthStencilState`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 43 is `RSSetState`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> () =
                std::mem::transmute(self.vtable_slot(43));
            f(self.as_raw(), raw);
        }
    }

    /// `ID3D11DeviceContext::RSSetViewports` (slot 44) for a single viewport.
    #[inline]
    pub fn rs_set_viewport(&self, viewport: &[f32; 6]) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 44 is `RSSetViewports`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, *const [f32; 6]) -> () =
                std::mem::transmute(self.vtable_slot(44));
            f(self.as_raw(), 1, viewport);
        }
    }

    /// `ID3D11DeviceContext::RSSetScissorRects` (slot 45) for 0 or 1 scissor rect.
    #[inline]
    pub fn rs_set_scissor_rect(&self, rect: Option<&[i32; 4]>) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 45 is `RSSetScissorRects`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 47 is `CopyResource`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 47 is `CopyResource`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 48 is `UpdateSubresource`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 50 is `ClearRenderTargetView`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 57 is `ResolveSubresource`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 57 is `ResolveSubresource`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(60));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    /// `ID3D11DeviceContext::DSSetShader(NULL, NULL, 0)` (slot 64).
    #[inline]
    pub fn ds_clear_shader(&self) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 57 is `ResolveSubresource`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, usize, u32) -> () =
                std::mem::transmute(self.vtable_slot(64));
            f(self.as_raw(), 0, 0, 0);
        }
    }

    /// `ID3D11DeviceContext::Flush` (slot 111).
    #[inline]
    pub fn flush(&self) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 111 is `Flush`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 110 is `ClearState`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, u32, u32) -> () =
                std::mem::transmute(self.vtable_slot(13));
            f(self.as_raw(), vertex_count, start_vertex_location);
        }
    }

    #[inline]
    fn clear_state(&self) {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext` whose vtable slot 110 is `ClearState`, and all borrowed arguments/out-pointers stay valid for the call.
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
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext4` whose vtable slot 147 is `Signal`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u64) -> i32 =
                std::mem::transmute(self.vtable_slot(147));
            f(self.as_raw(), fence.as_raw(), value)
        }
    }

    /// `ID3D11DeviceContext4::Wait` (slot 148).
    #[inline]
    pub fn wait(&self, fence: &ComPtr<ID3D11Fence>, value: u64) -> i32 {
        // SAFETY: `self.ptr` is a valid `ID3D11DeviceContext4` whose vtable slot 148 is `Wait`, and all borrowed arguments/out-pointers stay valid for the call.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize, u64) -> i32 =
                std::mem::transmute(self.vtable_slot(148));
            f(self.as_raw(), fence.as_raw(), value)
        }
    }
}
