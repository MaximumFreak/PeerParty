use peerparty_base::com::ComPtr;
use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HANDLE;

use super::com::{D3d12DeviceVscExt, ID3D12Fence, ID3D12Resource};
use super::types::{
    DXGI_USAGE_UNORDERED_ACCESS, GENERIC_ALL, STATE_COMMON, fence_completed, wait_fence_idle,
};
use crate::log;
use crate::video::capture::{self, Kind as CaptureKind};
use crate::video::com::ID3D12Device;
use crate::video::d3d12::d3d12_com::ResourceDesc;

#[repr(C)]
pub(super) struct HeapProperties {
    kind: u32,
    cpu_page: u32,
    pool: u32,
    creation_mask: u32,
    visible_mask: u32,
}

/// `SLOTS` shared committed D3D12 textures and 2 shared D3D12 fences (`content` + `release`).
pub(super) struct SharedD3d12Ring {
    pub(super) textures: [Option<ComPtr<ID3D12Resource>>; SLOTS],
    pub(super) content: Option<ComPtr<ID3D12Fence>>,
    pub(super) release_fence: Option<ComPtr<ID3D12Fence>>,
    pub(super) handles: Vec<HANDLE>,
    pub(super) generation: u32,
    width: u32,
    height: u32,
    format: u32,
    pub(super) last_signaled: u64,
}

// SAFETY: COM pointers and handles in `SharedD3d12Ring` are exclusively owned and guarded by the swapchain mutex.
unsafe impl Send for SharedD3d12Ring {}

impl SharedD3d12Ring {
    pub(super) fn new(
        device: &ComPtr<ID3D12Device>,
        width: u32,
        height: u32,
        format: u32,
        usage: u32,
    ) -> Option<Self> {
        let mut ring = Self {
            textures: [const { None }; SLOTS],
            content: None,
            release_fence: None,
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
            // ID3D12Device::CreateCommittedResource is slot 27 (D3D12_HEAP_FLAG_SHARED = 0x1).
            let tex = match device.create_committed_resource(&heap, 0x1, &desc, STATE_COMMON) {
                Ok(t) => t,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain shared texture failed ({hr:#x}); falling back"
                    );
                    return None;
                }
            };
            let h = match device.create_shared_handle(&tex, GENERIC_ALL) {
                Ok(h) => h,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain shared handle failed ({hr:#x}); falling back"
                    );
                    return None;
                }
            };
            *slot = Some(tex);
            ring.handles.push(h);
        }
        for fence_slot in [&mut ring.content, &mut ring.release_fence] {
            // ID3D12Device::CreateFence is slot 36 (D3D12_FENCE_FLAG_SHARED = 0x1).
            let fence = match device.create_fence(0, 0x1) {
                Ok(f) => f,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain shared fence failed ({hr:#x}); falling back"
                    );
                    return None;
                }
            };
            let h = match device.create_shared_handle(&fence, GENERIC_ALL) {
                Ok(h) => h,
                Err(hr) => {
                    log!(
                        "video: virtual DXGI swapchain shared handle failed ({hr:#x}); falling back"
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
            "d3d12",
        );
    }
}

impl Drop for SharedD3d12Ring {
    fn drop(&mut self) {
        if !wait_fence_idle(self.content.as_ref(), self.last_signaled) {
            log!(
                "video: virtual DXGI swapchain GPU work didn't finish in 1 s; leaving textures alive"
            );
            for t in &mut self.textures {
                std::mem::forget(t.take());
            }
            std::mem::forget(self.content.take());
            std::mem::forget(self.release_fence.take());
            capture::retire(std::mem::take(&mut self.handles));
            return;
        }
        for t in &mut self.textures {
            drop(t.take());
        }
        drop(self.content.take());
        drop(self.release_fence.take());
        capture::retire(std::mem::take(&mut self.handles));
    }
}
