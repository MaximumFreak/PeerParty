use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11RenderTargetView, ID3D11Texture2D, Texture2dDesc,
};
use peerparty_base::com::dxgi::IDXGIResource1;
use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HANDLE;

use super::d3d11_views;
use super::types::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS,
    D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED_NT, DXGI_SHARED_RESOURCE_READ_WRITE,
    DXGI_USAGE_SHADER_INPUT, DXGI_USAGE_UNORDERED_ACCESS, GENERIC_ALL, fence_completed,
    wait_fence_idle,
};
use crate::log;
use crate::video::capture::{self, Kind as CaptureKind};

/// `SLOTS` shared D3D11 textures and 2 shared D3D11 fences (`content` + `release`), plus
/// an optional internal MSAA backbuffer resolved into the active ring slot on `Present`.
pub(super) struct SharedD3d11Ring {
    pub(super) ctx: ComPtr<ID3D11DeviceContext>,
    pub(super) ctx4: ComPtr<ID3D11DeviceContext4>,
    pub(super) textures: [Option<ComPtr<ID3D11Texture2D>>; SLOTS],
    pub(super) msaa_backbuffer: Option<ComPtr<ID3D11Texture2D>>,
    pub(super) overlay_rtvs: [Option<ComPtr<ID3D11RenderTargetView>>; SLOTS],
    pub(super) content: Option<ComPtr<ID3D11Fence>>,
    pub(super) release_fence: Option<ComPtr<ID3D11Fence>>,
    pub(super) handles: Vec<HANDLE>,
    pub(super) generation: u32,
    width: u32,
    height: u32,
    pub(super) format: u32,
    tex_format: u32,
    pub(super) last_signaled: u64,
}

// SAFETY: COM pointers and handles in `SharedD3d11Ring` are exclusively owned and guarded by the swapchain mutex.
unsafe impl Send for SharedD3d11Ring {}

impl SharedD3d11Ring {
    pub(super) fn new(
        device: &ComPtr<ID3D11Device>,
        width: u32,
        height: u32,
        format: u32,
        usage: u32,
        sample_count: u32,
        sample_quality: u32,
    ) -> Option<Self> {
        let Some(dev5) = device.query::<ID3D11Device5>() else {
            log!("video: virtual DXGI swapchain (d3d11) requires ID3D11Device5; falling back");
            return None;
        };
        let Some(ctx) = device.immediate_context() else {
            log!(
                "video: virtual DXGI swapchain (d3d11) requires ID3D11DeviceContext4; falling back"
            );
            return None;
        };
        let Some(ctx4) = ctx.query::<ID3D11DeviceContext4>() else {
            log!(
                "video: virtual DXGI swapchain (d3d11) requires ID3D11DeviceContext4; falling back"
            );
            return None;
        };
        let tex_format = if d3d11_views::hooks_installed() {
            d3d11_views::typeless_backbuffer_format(format)
        } else {
            format
        };
        let mut ring = Self {
            ctx,
            ctx4,
            textures: [const { None }; SLOTS],
            msaa_backbuffer: None,
            overlay_rtvs: [const { None }; SLOTS],
            content: None,
            release_fence: None,
            handles: Vec::with_capacity(SLOTS + 2),
            generation: capture::next_generation(),
            width,
            height,
            format,
            tex_format,
            last_signaled: 0,
        };
        if sample_count > 1 {
            let mut msaa_bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
            if usage & DXGI_USAGE_UNORDERED_ACCESS != 0 {
                msaa_bind |= D3D11_BIND_UNORDERED_ACCESS;
            }
            let mut msaa_desc = Texture2dDesc {
                width,
                height,
                mip_levels: 1,
                array_size: 1,
                format: tex_format,
                sample_count,
                sample_quality,
                usage: 0, // D3D11_USAGE_DEFAULT
                bind_flags: msaa_bind,
                cpu_access: 0,
                misc: 0,
            };
            let mut res = device.create_texture_2d(&msaa_desc, None);
            if res.is_err() && usage & (DXGI_USAGE_SHADER_INPUT | DXGI_USAGE_UNORDERED_ACCESS) == 0
            {
                msaa_desc.bind_flags = D3D11_BIND_RENDER_TARGET;
                res = device.create_texture_2d(&msaa_desc, None);
            }
            let msaa_tex = match res {
                Ok(t) => t,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain (d3d11) MSAA {}x (q={sample_quality}, format {tex_format}) backbuffer failed ({hr:#x}); falling back",
                        sample_count
                    );
                    return None;
                }
            };
            if tex_format != format {
                d3d11_views::register(msaa_tex.as_raw(), format, true);
            }
            ring.msaa_backbuffer = Some(msaa_tex);
        }
        let mut bind_flags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
        if sample_count == 1 && usage & DXGI_USAGE_UNORDERED_ACCESS != 0 {
            bind_flags |= D3D11_BIND_UNORDERED_ACCESS;
        }
        let desc = Texture2dDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format: tex_format,
            sample_count: 1,
            sample_quality: 0,
            usage: 0, // D3D11_USAGE_DEFAULT
            bind_flags,
            cpu_access: 0,
            misc: D3D11_RESOURCE_MISC_SHARED_NT,
        };
        for slot in &mut ring.textures {
            let tex = match device.create_texture_2d(&desc, None) {
                Ok(t) => t,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain (d3d11) shared texture failed ({hr:#x}); falling back"
                    );
                    return None;
                }
            };
            let res = tex.query::<IDXGIResource1>()?;
            let h = match res.create_shared_handle(DXGI_SHARED_RESOURCE_READ_WRITE) {
                Ok(h) => h,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain (d3d11) shared texture handle failed ({hr:#x}); falling back"
                    );
                    return None;
                }
            };
            if tex_format != format {
                d3d11_views::register(tex.as_raw(), format, false);
            }
            *slot = Some(tex);
            ring.handles.push(h);
        }
        for fence_slot in [&mut ring.content, &mut ring.release_fence] {
            let fence = match dev5.create_fence(0, D3D11_FENCE_FLAG_SHARED) {
                Ok(f) => f,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain (d3d11) shared fence failed ({hr:#x}); falling back"
                    );
                    return None;
                }
            };
            let h = match fence.create_shared_handle(GENERIC_ALL) {
                Ok(h) => h,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain (d3d11) shared fence handle failed ({hr:#x}); falling back"
                    );
                    return None;
                }
            };
            *fence_slot = Some(fence);
            ring.handles.push(h);
        }
        Some(ring)
    }

    pub(super) fn release_completed(&self) -> u64 {
        fence_completed(self.release_fence.as_ref())
    }

    pub(super) fn report_replacing(&self, replacing: Option<u32>, color_space: u32) {
        if self.handles.len() < SLOTS + 2 {
            return;
        }
        let kind = CaptureKind {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space,
        };
        let (Some(tex), Some(&content), Some(&release)) = (
            self.handles.get(..SLOTS),
            self.handles.get(SLOTS),
            self.handles.get(SLOTS + 1),
        ) else {
            return;
        };
        capture::report_replacing(
            replacing,
            self.generation,
            tex,
            content,
            release,
            kind,
            "d3d11",
        );
    }
}

impl Drop for SharedD3d11Ring {
    fn drop(&mut self) {
        if !wait_fence_idle(self.content.as_ref(), self.last_signaled) {
            log!(
                "video: virtual DXGI swapchain (d3d11) GPU work didn't finish in 1 s; leaving textures alive"
            );
            for rtv in &mut self.overlay_rtvs {
                std::mem::forget(rtv.take());
            }
            std::mem::forget(self.msaa_backbuffer.take());
            for t in &mut self.textures {
                std::mem::forget(t.take());
            }
            std::mem::forget(self.content.take());
            std::mem::forget(self.release_fence.take());
            capture::retire(std::mem::take(&mut self.handles));
            return;
        }
        // Unregister only after confirming we are actually dropping the textures, so
        // leaked textures (above) keep their NULL-desc metadata while still avoiding ABA
        // reuse hits on freed addresses.
        if self.tex_format != self.format {
            if let Some(t) = self.msaa_backbuffer.as_ref() {
                d3d11_views::unregister(t.as_raw());
            }
            for t in self.textures.iter().flatten() {
                d3d11_views::unregister(t.as_raw());
            }
        }
        for rtv in &mut self.overlay_rtvs {
            drop(rtv.take());
        }
        drop(self.msaa_backbuffer.take());
        for t in &mut self.textures {
            drop(t.take());
        }
        drop(self.content.take());
        drop(self.release_fence.take());
        capture::retire(std::mem::take(&mut self.handles));
    }
}
