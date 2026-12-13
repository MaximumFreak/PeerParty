use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HANDLE;

use super::{
    DXGI_USAGE_UNORDERED_ACCESS, GENERIC_ALL, STATE_COMMON, fence_completed, wait_fence_idle,
};
use crate::log;
use crate::video::capture::{self, Kind as CaptureKind, ResourceDesc};
use crate::video::com::{Guid, IID_ID3D12FENCE, IID_ID3D12RESOURCE, release, vcall};

#[repr(C)]
struct HeapProperties {
    kind: u32,
    cpu_page: u32,
    pool: u32,
    creation_mask: u32,
    visible_mask: u32,
}

/// `SLOTS` shared committed D3D12 textures and 2 shared D3D12 fences (`content` + `release`).
pub(super) struct SharedD3d12Ring {
    pub(super) textures: [usize; SLOTS],
    pub(super) content: usize,
    pub(super) release_fence: usize,
    pub(super) handles: Vec<HANDLE>,
    pub(super) generation: u32,
    width: u32,
    height: u32,
    format: u32,
    pub(super) last_signaled: u64,
}

unsafe impl Send for SharedD3d12Ring {}

impl SharedD3d12Ring {
    pub(super) fn new(
        device: usize,
        width: u32,
        height: u32,
        format: u32,
        usage: u32,
    ) -> Option<Self> {
        let mut ring = Self {
            textures: [0; SLOTS],
            content: 0,
            release_fence: 0,
            handles: Vec::with_capacity(SLOTS + 2),
            generation: capture::next_generation(),
            width,
            height,
            format,
            last_signaled: 0,
        };
        let heap = HeapProperties {
            kind: 1,
            cpu_page: 0,
            pool: 0,
            creation_mask: 0,
            visible_mask: 0,
        };
        let mut res_flags = 0x1 | 0x20; // ALLOW_RENDER_TARGET | ALLOW_SIMULTANEOUS_ACCESS
        if usage & DXGI_USAGE_UNORDERED_ACCESS != 0 {
            res_flags |= 0x4; // ALLOW_UNORDERED_ACCESS
        }
        let desc = ResourceDesc {
            dimension: 3, // TEXTURE2D
            alignment: 0,
            width: u64::from(width),
            height,
            depth: 1,
            mips: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: res_flags,
        };
        for slot in &mut ring.textures {
            let mut tex = 0usize;
            // ID3D12Device::CreateCommittedResource is slot 27 (D3D12_HEAP_FLAG_SHARED = 0x1).
            let hr = vcall!(
                device,
                27,
                fn(
                    *const HeapProperties,
                    u32,
                    *const ResourceDesc,
                    u32,
                    usize,
                    *const Guid,
                    *mut usize,
                ) -> i32,
                &heap,
                0x1,
                &desc,
                STATE_COMMON,
                0,
                &IID_ID3D12RESOURCE,
                &mut tex
            );
            if hr < 0 || tex == 0 {
                log!("video: virtual DXGI swapchain shared texture failed ({hr:#x}); falling back");
                return None;
            }
            *slot = tex;
        }
        for fence in [&mut ring.content, &mut ring.release_fence] {
            // ID3D12Device::CreateFence is slot 36 (D3D12_FENCE_FLAG_SHARED = 0x1).
            let hr = vcall!(
                device,
                36,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                0x1,
                &IID_ID3D12FENCE,
                fence
            );
            if hr < 0 || *fence == 0 {
                log!("video: virtual DXGI swapchain shared fence failed ({hr:#x}); falling back");
                return None;
            }
        }
        let objects: [usize; SLOTS + 2] = [
            ring.textures[0],
            ring.textures[1],
            ring.textures[2],
            ring.content,
            ring.release_fence,
        ];
        for o in objects {
            let mut h: HANDLE = std::ptr::null_mut();
            // ID3D12Device::CreateSharedHandle is slot 31.
            let hr = vcall!(
                device,
                31,
                fn(usize, usize, u32, usize, *mut HANDLE) -> i32,
                o,
                0,
                GENERIC_ALL,
                0,
                &mut h
            );
            if hr < 0 || h.is_null() {
                log!("video: virtual DXGI swapchain shared handle failed ({hr:#x}); falling back");
                return None;
            }
            ring.handles.push(h);
        }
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
            "d3d12",
        );
    }
}

impl Drop for SharedD3d12Ring {
    fn drop(&mut self) {
        if !wait_fence_idle(self.content, self.last_signaled) {
            log!(
                "video: virtual DXGI swapchain GPU work didn't finish in 1 s; leaving textures alive"
            );
            capture::retire(std::mem::take(&mut self.handles));
            return;
        }
        for t in self.textures {
            release(t);
        }
        release(self.content);
        release(self.release_fence);
        capture::retire(std::mem::take(&mut self.handles));
    }
}
