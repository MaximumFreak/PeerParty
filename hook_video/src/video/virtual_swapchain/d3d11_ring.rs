use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HANDLE;

use super::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS,
    D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED_NT, DXGI_SHARED_RESOURCE_READ_WRITE,
    DXGI_USAGE_SHADER_INPUT, DXGI_USAGE_UNORDERED_ACCESS, GENERIC_ALL, fence_completed,
    wait_fence_idle,
};
use crate::log;
use crate::video::capture::{self, Kind as CaptureKind};
use crate::video::com::{
    self, Guid, IID_ID3D11DEVICE5, IID_ID3D11DEVICECONTEXT4, IID_ID3D11FENCE, IID_IDXGIRESOURCE1,
    Texture2dDesc, release, vcall,
};

/// `SLOTS` shared D3D11 textures and 2 shared D3D11 fences (`content` + `release`), plus
/// an optional internal MSAA backbuffer resolved into the active ring slot on `Present`.
pub(super) struct SharedD3d11Ring {
    pub(super) ctx: usize,
    pub(super) ctx4: usize,
    pub(super) textures: [usize; SLOTS],
    pub(super) msaa_backbuffer: usize,
    pub(super) overlay_rtvs: [usize; SLOTS],
    pub(super) content: usize,
    pub(super) release_fence: usize,
    pub(super) handles: Vec<HANDLE>,
    pub(super) generation: u32,
    width: u32,
    height: u32,
    pub(super) format: u32,
    pub(super) last_signaled: u64,
}

unsafe impl Send for SharedD3d11Ring {}

impl SharedD3d11Ring {
    pub(super) fn new(
        device: usize,
        width: u32,
        height: u32,
        format: u32,
        usage: u32,
        sample_count: u32,
        sample_quality: u32,
    ) -> Option<Self> {
        let dev5 = com::query(device, &IID_ID3D11DEVICE5);
        if dev5 == 0 {
            log!("video: virtual DXGI swapchain (d3d11) requires ID3D11Device5; falling back");
            return None;
        }
        let mut ctx = 0usize;
        // ID3D11Device::GetImmediateContext is slot 40.
        vcall!(device, 40, fn(*mut usize) -> (), &mut ctx);
        let ctx4 = if ctx != 0 {
            com::query(ctx, &IID_ID3D11DEVICECONTEXT4)
        } else {
            0
        };
        let mut ring = Self {
            ctx,
            ctx4,
            textures: [0; SLOTS],
            msaa_backbuffer: 0,
            overlay_rtvs: [0; SLOTS],
            content: 0,
            release_fence: 0,
            handles: Vec::with_capacity(SLOTS + 2),
            generation: capture::next_generation(),
            width,
            height,
            format,
            last_signaled: 0,
        };
        if ring.ctx == 0 || ring.ctx4 == 0 {
            release(dev5);
            log!(
                "video: virtual DXGI swapchain (d3d11) requires ID3D11DeviceContext4; falling back"
            );
            return None;
        }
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
                format,
                sample_count,
                sample_quality,
                usage: 0, // D3D11_USAGE_DEFAULT
                bind_flags: msaa_bind,
                cpu_access: 0,
                misc: 0,
            };
            let mut msaa_tex = 0usize;
            // ID3D11Device::CreateTexture2D is slot 5.
            let mut hr = vcall!(
                device,
                5,
                fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                &msaa_desc,
                0,
                &mut msaa_tex
            );
            if (hr < 0 || msaa_tex == 0)
                && usage & (DXGI_USAGE_SHADER_INPUT | DXGI_USAGE_UNORDERED_ACCESS) == 0
            {
                msaa_desc.bind_flags = D3D11_BIND_RENDER_TARGET;
                hr = vcall!(
                    device,
                    5,
                    fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                    &msaa_desc,
                    0,
                    &mut msaa_tex
                );
            }
            if hr < 0 || msaa_tex == 0 {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) MSAA {}x (q={sample_quality}, format {format}) backbuffer failed ({hr:#x}); falling back",
                    sample_count
                );
                return None;
            }
            ring.msaa_backbuffer = msaa_tex;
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
            format,
            sample_count: 1,
            sample_quality: 0,
            usage: 0, // D3D11_USAGE_DEFAULT
            bind_flags,
            cpu_access: 0,
            misc: D3D11_RESOURCE_MISC_SHARED_NT,
        };
        for i in 0..SLOTS {
            let mut tex = 0usize;
            // ID3D11Device::CreateTexture2D is slot 5.
            let hr = vcall!(
                device,
                5,
                fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                &desc,
                0,
                &mut tex
            );
            if hr < 0 || tex == 0 {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared texture failed ({hr:#x}); falling back"
                );
                return None;
            }
            ring.textures[i] = tex;
            let res = com::query(tex, &IID_IDXGIRESOURCE1);
            if res == 0 {
                release(dev5);
                return None;
            }
            let mut h: HANDLE = std::ptr::null_mut();
            // IDXGIResource1::CreateSharedHandle is slot 13.
            let hr = vcall!(
                res,
                13,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                DXGI_SHARED_RESOURCE_READ_WRITE,
                0,
                &mut h
            );
            release(res);
            if hr < 0 || h.is_null() {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared texture handle failed ({hr:#x}); falling back"
                );
                return None;
            }
            ring.handles.push(h);
        }
        for fence in [&mut ring.content, &mut ring.release_fence] {
            // ID3D11Device5::CreateFence is slot 68.
            let hr = vcall!(
                dev5,
                68,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                D3D11_FENCE_FLAG_SHARED,
                &IID_ID3D11FENCE,
                fence
            );
            if hr < 0 || *fence == 0 {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared fence failed ({hr:#x}); falling back"
                );
                return None;
            }
            let mut h: HANDLE = std::ptr::null_mut();
            // ID3D11Fence::CreateSharedHandle is slot 7.
            let hr = vcall!(
                *fence,
                7,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                GENERIC_ALL,
                0,
                &mut h
            );
            if hr < 0 || h.is_null() {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared fence handle failed ({hr:#x}); falling back"
                );
                return None;
            }
            ring.handles.push(h);
        }
        release(dev5);
        Some(ring)
    }

    pub(super) fn release_completed(&self) -> u64 {
        fence_completed(self.release_fence)
    }

    pub(super) fn report(&self, color_space: u32) {
        if self.handles.len() < SLOTS + 2 {
            return;
        }
        let kind = CaptureKind {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space,
        };
        capture::report(
            self.generation,
            &self.handles[..SLOTS],
            self.handles[SLOTS],
            self.handles[SLOTS + 1],
            kind,
            "d3d11",
        );
    }
}

impl Drop for SharedD3d11Ring {
    fn drop(&mut self) {
        if !wait_fence_idle(self.content, self.last_signaled) {
            log!(
                "video: virtual DXGI swapchain (d3d11) GPU work didn't finish in 1 s; leaving textures alive"
            );
            release(self.ctx4);
            release(self.ctx);
            capture::retire(std::mem::take(&mut self.handles));
            return;
        }
        for rtv in self.overlay_rtvs {
            release(rtv);
        }
        release(self.msaa_backbuffer);
        for t in self.textures {
            release(t);
        }
        release(self.content);
        release(self.release_fence);
        release(self.ctx4);
        release(self.ctx);
        capture::retire(std::mem::take(&mut self.handles));
    }
}
