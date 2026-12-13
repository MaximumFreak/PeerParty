//! Direct3D 12 shared-texture capture (`D3d12Capture`, `D3d12Frames`).

use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::super::com::{
    Guid, IID_ID3D12COMMANDALLOCATOR, IID_ID3D12FENCE, IID_ID3D12GRAPHICSCOMMANDLIST,
    IID_ID3D12RESOURCE, IID_IDXGISWAPCHAIN3, query, release, vcall,
};
use super::d3d11::GENERIC_ALL;
use super::ring::{pick_ready, publish, report, retire};
use super::{Kind, epoch, next_generation, typeless};
use crate::log;

#[repr(C)]
pub(super) struct HeapProperties {
    pub(super) kind: u32,
    pub(super) cpu_page: u32,
    pub(super) pool: u32,
    pub(super) creation_mask: u32,
    pub(super) visible_mask: u32,
}

#[repr(C)]
pub(in crate::video) struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth: u16,
    pub mips: u16,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub layout: u32,
    pub flags: u32,
}

#[repr(C)]
pub(super) struct Barrier {
    kind: u32,
    flags: u32,
    resource: usize,
    subresource: u32,
    before: u32,
    after: u32,
}

pub(super) const STATE_COMMON: u32 = 0;
const STATE_COPY_DEST: u32 = 0x400;
const STATE_COPY_SOURCE: u32 = 0x800;

pub(super) fn barrier(resource: usize, before: u32, after: u32) -> Barrier {
    // D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, all subresources.
    Barrier {
        kind: 0,
        flags: 0,
        resource,
        subresource: 0xffff_ffff,
        before,
        after,
    }
}

/// A Direct3D 12 game's frames: three shared committed textures and two shared fences on
/// its device, and a ring of command lists that copy the presented buffer into a slot on
/// its direct queue.
pub struct D3d12Capture {
    device: usize,
    queue: usize,
    textures: [usize; SLOTS],
    content: usize,
    release_fence: usize,
    pub(super) handles: Vec<HANDLE>,
    /// (allocator, command list, the content value its last copy finishes at).
    lists: Vec<(usize, usize, u64)>,
    pub(super) generation: u32,
    width: u32,
    height: u32,
    format: u32,
    value: u64,
}

unsafe impl Send for D3d12Capture {}

impl D3d12Capture {
    pub(in crate::video) fn new(
        device: usize,
        queue: usize,
        width: u32,
        height: u32,
        format: u32,
    ) -> Option<D3d12Capture> {
        vcall!(device, 1, fn() -> u32);
        vcall!(queue, 1, fn() -> u32);
        let mut c = D3d12Capture {
            device,
            queue,
            textures: [0; SLOTS],
            content: 0,
            release_fence: 0,
            handles: Vec::new(),
            lists: Vec::new(),
            generation: next_generation(),
            width,
            height,
            format,
            value: 0,
        };
        c.make().then_some(c)
    }

    pub(in crate::video) fn report_as(&self, color_space: u32, api: &str) {
        let kind = Kind {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space,
        };
        report(
            self.generation,
            &self.handles[..SLOTS],
            self.handles[SLOTS],
            self.handles[SLOTS + 1],
            kind,
            api,
        );
    }

    pub(in crate::video) fn content_fence(&self) -> usize {
        self.content
    }

    #[cfg(test)]
    pub(in crate::video) fn handle(&self, slot: usize) -> HANDLE {
        self.handles[slot]
    }

    fn make(&mut self) -> bool {
        let heap = HeapProperties {
            kind: 1,
            cpu_page: 0,
            pool: 0,
            creation_mask: 0,
            visible_mask: 0,
        }; // DEFAULT
        let desc = ResourceDesc {
            dimension: 3, // TEXTURE2D
            alignment: 0,
            width: u64::from(self.width),
            height: self.height,
            depth: 1,
            mips: 1,
            format: self.format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0x1 | 0x20, // ALLOW_RENDER_TARGET | ALLOW_SIMULTANEOUS_ACCESS
        };
        for i in 0..SLOTS {
            let mut tex = 0usize;
            // ID3D12Device::CreateCommittedResource is slot 27 (heap flag SHARED).
            let hr = vcall!(
                self.device,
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
                log!("video: a shared Direct3D 12 texture couldn't be made ({hr:#x})");
                return false;
            }
            self.textures[i] = tex;
        }
        for fence in [&mut self.content, &mut self.release_fence] {
            // ID3D12Device::CreateFence is slot 36 (D3D12_FENCE_FLAG_SHARED).
            let hr = vcall!(
                self.device,
                36,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                0x1,
                &IID_ID3D12FENCE,
                fence
            );
            if hr < 0 || *fence == 0 {
                log!("video: a shared Direct3D 12 fence couldn't be made ({hr:#x})");
                return false;
            }
        }
        let objects: Vec<usize> = self
            .textures
            .iter()
            .copied()
            .chain([self.content, self.release_fence])
            .collect();
        for o in objects {
            let mut h: HANDLE = std::ptr::null_mut();
            // ID3D12Device::CreateSharedHandle is slot 31.
            let hr = vcall!(
                self.device,
                31,
                fn(usize, usize, u32, usize, *mut HANDLE) -> i32,
                o,
                0,
                GENERIC_ALL,
                0,
                &mut h
            );
            if hr < 0 || h.is_null() {
                log!("video: a Direct3D 12 shared handle couldn't be made ({hr:#x})");
                return false;
            }
            self.handles.push(h);
        }
        for _ in 0..SLOTS {
            let (mut alloc, mut list) = (0usize, 0usize);
            // ID3D12Device::CreateCommandAllocator (9) and CreateCommandList (12), DIRECT.
            if vcall!(
                self.device,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &IID_ID3D12COMMANDALLOCATOR,
                &mut alloc
            ) < 0
            {
                log!("video: no Direct3D 12 command allocator for copying frames");
                return false;
            }
            if vcall!(
                self.device,
                12,
                fn(u32, u32, usize, usize, *const Guid, *mut usize) -> i32,
                0,
                0,
                alloc,
                0,
                &IID_ID3D12GRAPHICSCOMMANDLIST,
                &mut list
            ) < 0
            {
                log!("video: no Direct3D 12 command list for copying frames");
                release(alloc);
                return false;
            }
            // A new list is open: closed until it's used.
            vcall!(list, 9, fn() -> i32);
            self.lists.push((alloc, list, 0));
        }
        true
    }

    fn completed(fence: usize) -> u64 {
        // ID3D12Fence::GetCompletedValue is slot 8.
        vcall!(fence, 8, fn() -> u64)
    }

    /// Copies `buffer` (the back buffer about to be presented) into a free slot, returning
    /// the signalled content-fence value if a copy was submitted.
    pub(in crate::video) fn capture_and_signal(&mut self, buffer: usize) -> Option<u64> {
        let done = Self::completed(self.content);
        let li = self.lists.iter().position(|l| l.2 <= done)?;
        let slot = pick_ready(self.generation, Self::completed(self.release_fence), done)?;
        let (alloc, list, _) = self.lists[li];
        // ID3D12CommandAllocator::Reset (8); ID3D12GraphicsCommandList::Reset (10).
        if vcall!(alloc, 8, fn() -> i32) < 0
            || vcall!(list, 10, fn(usize, usize) -> i32, alloc, 0) < 0
        {
            return None;
        }
        let dst = self.textures[slot];
        let before = [
            barrier(buffer, STATE_COMMON, STATE_COPY_SOURCE),
            barrier(dst, STATE_COMMON, STATE_COPY_DEST),
        ];
        let after = [
            barrier(buffer, STATE_COPY_SOURCE, STATE_COMMON),
            barrier(dst, STATE_COPY_DEST, STATE_COMMON),
        ];
        // ResourceBarrier (26), CopyResource (17), Close (9).
        vcall!(list, 26, fn(u32, *const Barrier) -> (), 2, before.as_ptr());
        vcall!(list, 17, fn(usize, usize) -> (), dst, buffer);
        vcall!(list, 26, fn(u32, *const Barrier) -> (), 2, after.as_ptr());
        if vcall!(list, 9, fn() -> i32) < 0 {
            return None;
        }
        // ID3D12CommandQueue::ExecuteCommandLists (10), then Signal (14).
        vcall!(self.queue, 10, fn(u32, *const usize) -> (), 1, &list);
        self.value += 1;
        vcall!(
            self.queue,
            14,
            fn(usize, u64) -> i32,
            self.content,
            self.value
        );
        self.lists[li].2 = self.value;
        publish(self.generation, slot, self.value);
        Some(self.value)
    }

    /// Copies `buffer` (the back buffer about to be presented) into a free slot.
    pub(super) fn capture(&mut self, buffer: usize) {
        let _ = self.capture_and_signal(buffer);
    }
}

impl Drop for D3d12Capture {
    fn drop(&mut self) {
        // The lists may still be running: wait (briefly) for the last copy.
        let last = self.value;
        if last > 0 && Self::completed(self.content) < last {
            let ev = unsafe {
                windows_sys::Win32::System::Threading::CreateEventW(
                    std::ptr::null(),
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if !ev.is_null() {
                // ID3D12Fence::SetEventOnCompletion is slot 9.
                vcall!(self.content, 9, fn(u64, HANDLE) -> i32, last, ev);
                unsafe {
                    windows_sys::Win32::System::Threading::WaitForSingleObject(ev, 1000);
                    CloseHandle(ev);
                }
            }
        }
        if last > 0 && Self::completed(self.content) < last {
            // Still running (a hung GPU, or a device being removed): its allocators,
            // lists and textures are left alive rather than freed under the GPU.
            log!(
                "video: a Direct3D 12 frame copy didn't finish in a second; its objects are left alive rather than freed while in use"
            );
            self.lists.clear();
            retire(std::mem::take(&mut self.handles));
            return;
        }
        for (alloc, list, _) in self.lists.drain(..) {
            release(list);
            release(alloc);
        }
        for t in self.textures {
            release(t);
        }
        release(self.content);
        release(self.release_fence);
        release(self.queue);
        release(self.device);
        retire(std::mem::take(&mut self.handles));
    }
}

/// A Direct3D 12 swap chain's capture: remade when its buffers change.
#[derive(Default)]
pub struct D3d12Frames {
    cap: Option<D3d12Capture>,
    /// Device, queue, frames and session setup (`epoch`) the capture was made for.
    made_for: (usize, usize, Kind, u64),
}

unsafe impl Send for D3d12Frames {}

impl D3d12Frames {
    /// Copies the buffer `swap` is about to present (its values in `color_space`), on
    /// `queue` of `device`.
    pub fn capture(&mut self, device: usize, queue: usize, swap: usize, color_space: u32) {
        let swap3 = query(swap, &IID_IDXGISWAPCHAIN3);
        if swap3 == 0 {
            crate::log_throttled!(1, |_| log!(
                "video: this Direct3D 12 swap chain has no IDXGISwapChain3; its frames can't be copied"
            ));
            return;
        }
        // IDXGISwapChain3::GetCurrentBackBufferIndex (36); IDXGISwapChain::GetBuffer (9).
        let index = vcall!(swap3, 36, fn() -> u32);
        let mut buffer = 0usize;
        let hr = vcall!(
            swap3,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            index,
            &IID_ID3D12RESOURCE,
            &mut buffer
        );
        release(swap3);
        if hr < 0 || buffer == 0 {
            return;
        }
        let mut desc: ResourceDesc = unsafe { std::mem::zeroed() };
        // ID3D12Resource::GetDesc (slot 10) returns its struct through a hidden pointer.
        vcall!(
            buffer,
            10,
            fn(*mut ResourceDesc) -> *mut ResourceDesc,
            &mut desc
        );
        let (w, h, fmt) = (desc.width as u32, desc.height, typeless(desc.format));
        let kind = Kind {
            width: w,
            height: h,
            format: fmt,
            color_space,
        };
        // The queue too: copies go on the queue the frames are presented on.
        let want = (device, queue, kind, epoch());
        if self.made_for != want {
            self.cap = None;
            self.made_for = want;
            if desc.sample_count > 1 {
                log!(
                    "video: this Direct3D 12 swap chain is multisampled; the session shows the copy's window instead"
                );
            }
            if w > 0 && h > 0 && desc.sample_count <= 1 {
                self.cap = D3d12Capture::new(device, queue, w, h, fmt);
                if let Some(c) = &self.cap {
                    report(
                        c.generation,
                        &c.handles[..SLOTS],
                        c.handles[SLOTS],
                        c.handles[SLOTS + 1],
                        kind,
                        "d3d12",
                    );
                }
            }
        }
        if let Some(c) = self.cap.as_mut() {
            c.capture(buffer);
        }
        release(buffer);
    }
}
