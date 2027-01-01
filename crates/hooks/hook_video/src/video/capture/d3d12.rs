//! Direct3D 12 shared-texture capture (`D3d12Capture`, `D3d12Frames`).

use peerparty_base::com::{ComPtr, ComRef, IUnknown};
use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::super::d3d12::d3d12_com::{
    Barrier, D3d12CommandAllocatorExt, D3d12CommandQueueExt, D3d12DeviceExt, D3d12FenceExt,
    D3d12GraphicsCommandListExt, D3d12ResourceExt, DxgiSwapChain3Ext, HeapProperties,
    ID3D12CommandAllocator, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource, IDXGISwapChain3, ResourceDesc,
};
use super::ring::{pick_ready, publish, report_replacing, retire};
use super::state::{GENERIC_ALL, Kind, epoch, is_fence_device_removed, next_generation, typeless};
use crate::log;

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

struct CommandListEntry {
    list: ComPtr<ID3D12GraphicsCommandList>,
    allocator: ComPtr<ID3D12CommandAllocator>,
    value: u64,
}

/// A Direct3D 12 game's frames: three shared committed textures and two shared fences on
/// its device, and a ring of command lists that copy the presented buffer into a slot on
/// its direct queue.
///
/// Field declaration order ensures child resources and command lists are released before
/// `queue` and `device`.
pub struct D3d12Capture {
    /// (command list, allocator, the content value its last copy finishes at).
    lists: Vec<CommandListEntry>,
    textures: [Option<ComPtr<ID3D12Resource>>; SLOTS],
    content: Option<ComPtr<ID3D12Fence>>,
    release_fence: Option<ComPtr<ID3D12Fence>>,
    queue: Option<ComPtr<ID3D12CommandQueue>>,
    device: Option<ComPtr<ID3D12Device>>,
    pub(super) handles: Vec<HANDLE>,
    pub(in crate::video) generation: u32,
    width: u32,
    height: u32,
    format: u32,
    value: u64,
    device_removed: bool,
}

// SAFETY: D3D12 resources and command lists held here are synchronized behind a mutex.
unsafe impl Send for D3d12Capture {}

impl D3d12Capture {
    pub(in crate::video) fn new(
        device: usize,
        queue: usize,
        width: u32,
        height: u32,
        format: u32,
    ) -> Option<D3d12Capture> {
        // SAFETY: `device` is a live `ID3D12Device` pointer (or ReShade wrapper).
        let device = unsafe { super::super::com::unwrap_reshade::<ID3D12Device>(device) }
            // SAFETY: `device` is a live `ID3D12Device` pointer; `from_borrowed` AddRefs it.
            .or_else(|| unsafe { ComPtr::<ID3D12Device>::from_borrowed(device) })?;
        // SAFETY: `queue` is a live `ID3D12CommandQueue` pointer (or ReShade wrapper).
        let queue = unsafe { super::super::com::unwrap_reshade::<ID3D12CommandQueue>(queue) }
            // SAFETY: `queue` is a live `ID3D12CommandQueue` pointer; `from_borrowed` AddRefs it.
            .or_else(|| unsafe { ComPtr::<ID3D12CommandQueue>::from_borrowed(queue) })?;
        let mut c = D3d12Capture {
            lists: Vec::new(),
            textures: [const { None }; SLOTS],
            content: None,
            release_fence: None,
            queue: Some(queue),
            device: Some(device),
            handles: Vec::new(),
            generation: next_generation(),
            width,
            height,
            format,
            value: 0,
            device_removed: false,
        };
        c.make().then_some(c)
    }

    /// Whether a fence reported device removal (`GetCompletedValue() == u64::MAX`).
    pub(in crate::video) fn is_device_removed(&self) -> bool {
        self.device_removed
    }

    pub(in crate::video) fn report_as(&self, replacing: Option<u32>, color_space: u32, api: &str) {
        let kind = Kind {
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
        report_replacing(replacing, self.generation, tex, content, release, kind, api);
    }

    pub(in crate::video) fn content_fence(&self) -> usize {
        self.content.as_ref().map_or(0, ComPtr::as_raw)
    }

    #[cfg(test)]
    pub(in crate::video) fn handle(&self, slot: usize) -> HANDLE {
        self.handles[slot]
    }

    fn make(&mut self) -> bool {
        let Some(device) = self.device.as_ref() else {
            return false;
        };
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
        for slot in &mut self.textures {
            match device.create_committed_resource(&heap, 0x1, &desc, STATE_COMMON, 0) {
                Ok(tex) => *slot = Some(tex),
                Err(hr) => {
                    log!("video: a shared Direct3D 12 texture couldn't be made ({hr:#x})");
                    return false;
                }
            }
        }
        for fence in [&mut self.content, &mut self.release_fence] {
            match device.create_fence(0, 0x1) {
                Ok(f) => *fence = Some(f),
                Err(hr) => {
                    log!("video: a shared Direct3D 12 fence couldn't be made ({hr:#x})");
                    return false;
                }
            }
        }
        for tex in self.textures.iter().flatten() {
            match device.create_shared_handle(tex, GENERIC_ALL) {
                Ok(h) => self.handles.push(h),
                Err(hr) => {
                    log!("video: a Direct3D 12 shared handle couldn't be made ({hr:#x})");
                    return false;
                }
            }
        }
        for fence in [self.content.as_ref(), self.release_fence.as_ref()]
            .into_iter()
            .flatten()
        {
            match device.create_shared_handle(fence, GENERIC_ALL) {
                Ok(h) => self.handles.push(h),
                Err(hr) => {
                    log!("video: a Direct3D 12 shared handle couldn't be made ({hr:#x})");
                    return false;
                }
            }
        }
        for _ in 0..SLOTS {
            let Ok(alloc) = device.create_command_allocator(0) else {
                log!("video: no Direct3D 12 command allocator for copying frames");
                return false;
            };
            let Ok(list) = device.create_command_list(0, 0, &alloc, 0) else {
                log!("video: no Direct3D 12 command list for copying frames");
                return false;
            };
            // A new list is open: closed until it's used.
            let close_hr = list.close();
            if close_hr < 0 {
                log!("video: a Direct3D 12 command list couldn't be closed ({close_hr:#x})");
                return false;
            }
            self.lists.push(CommandListEntry {
                list,
                allocator: alloc,
                value: 0,
            });
        }
        true
    }

    /// Checks fence completion, command-list availability, and ring slot availability
    /// without querying the swapchain backbuffer. Sets `device_removed` if either fence
    /// reports `u64::MAX`.
    fn prepare_slot(&mut self) -> Option<(usize, usize)> {
        let content = self.content.as_ref()?;
        let release_fence = self.release_fence.as_ref()?;
        let done = if self.value == 0 {
            0
        } else {
            content.completed_value()
        };
        let released = release_fence.completed_value();
        if is_fence_device_removed(done) || is_fence_device_removed(released) {
            self.device_removed = true;
            return None;
        }
        let li = self.lists.iter().position(|l| l.value <= done)?;
        let slot = pick_ready(self.generation, released, done)?;
        Some((li, slot))
    }

    /// Copies `buffer` (the back buffer about to be presented) into a free slot, returning
    /// the signalled content-fence value if a copy was submitted.
    pub(in crate::video) fn capture_and_signal(&mut self, buffer: usize) -> Option<u64> {
        let (li, slot) = self.prepare_slot()?;
        self.capture_prepared(buffer, li, slot)
    }

    /// Copies `buffer` into the pre-selected command list entry `li` and ring `slot`.
    fn capture_prepared(&mut self, buffer: usize, li: usize, slot: usize) -> Option<u64> {
        // SAFETY: `buffer` is a live `ID3D12Resource` pointer borrowed for this call.
        let buf_ref = unsafe { ComRef::<ID3D12Resource>::from_raw(buffer) }?;
        let content = self.content.as_ref()?;
        let queue = self.queue.as_ref()?;
        let dst = self.textures.get(slot).and_then(Option::as_ref)?;
        let entry = self.lists.get_mut(li)?;
        if entry.allocator.reset() < 0 || entry.list.reset(&entry.allocator, 0) < 0 {
            return None;
        }
        let before = [
            barrier(buffer, STATE_COMMON, STATE_COPY_SOURCE),
            barrier(dst.as_raw(), STATE_COMMON, STATE_COPY_DEST),
        ];
        let after = [
            barrier(buffer, STATE_COPY_SOURCE, STATE_COMMON),
            barrier(dst.as_raw(), STATE_COPY_DEST, STATE_COMMON),
        ];
        entry.list.resource_barrier(&before);
        entry.list.copy_resource(dst, &buf_ref);
        entry.list.resource_barrier(&after);
        if entry.list.close() < 0 {
            return None;
        }
        queue.execute_command_list(&entry.list);
        let next = self.value.wrapping_add(1);
        if queue.signal(content, next) < 0 {
            // The command list was already submitted to the GPU without a fence signal:
            // retire this entry from reuse so its allocator is never reset while in flight.
            entry.value = u64::MAX;
            return None;
        }
        self.value = next;
        entry.value = self.value;
        publish(self.generation, slot, self.value);
        Some(self.value)
    }

    /// Copies `buffer` (the back buffer about to be presented) into a free slot.
    pub(super) fn capture(&mut self, buffer: usize) {
        let _ = self.capture_and_signal(buffer);
    }
}

fn should_leak_on_drop(last: u64, completed: Option<u64>, has_unsignaled: bool) -> bool {
    has_unsignaled || (last > 0 && completed.is_some_and(|c| c < last))
}

impl Drop for D3d12Capture {
    fn drop(&mut self) {
        // The lists may still be running: wait (briefly) for the last copy.
        let last = self.value;
        let has_unsignaled = self.lists.iter().any(|l| l.value == u64::MAX);
        if last > 0
            && self
                .content
                .as_ref()
                .is_some_and(|f| f.completed_value() < last)
        {
            // SAFETY: Null parameters create an unnamed auto-reset event.
            let ev = unsafe {
                windows_sys::Win32::System::Threading::CreateEventW(
                    std::ptr::null(),
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if !ev.is_null() {
                if self
                    .content
                    .as_ref()
                    .is_some_and(|content| content.set_event_on_completion(last, ev) >= 0)
                {
                    // SAFETY: `ev` is a valid event handle created above.
                    unsafe {
                        windows_sys::Win32::System::Threading::WaitForSingleObject(ev, 1000);
                    }
                }
                // SAFETY: Closing the event handle created above.
                unsafe {
                    CloseHandle(ev);
                }
            }
        }
        let completed = self.content.as_ref().map(|f| f.completed_value());
        if should_leak_on_drop(last, completed, has_unsignaled) {
            if has_unsignaled {
                // A `queue.signal` failed after `execute_command_list`: the GPU may still
                // execute that list, so leave all objects alive rather than freeing them.
                log!(
                    "video: a Direct3D 12 frame copy had an unsignaled command list; its objects are left alive rather than freed while in use"
                );
            } else {
                // Still running (a hung GPU, or a device being removed): its allocators,
                // lists and textures are left alive rather than freed under the GPU.
                log!(
                    "video: a Direct3D 12 frame copy didn't finish in a second; its objects are left alive rather than freed while in use"
                );
            }
            for entry in self.lists.drain(..) {
                let _ = entry.list.into_raw();
                let _ = entry.allocator.into_raw();
            }
            for t in &mut self.textures {
                if let Some(tex) = t.take() {
                    let _ = tex.into_raw();
                }
            }
            if let Some(f) = self.content.take() {
                let _ = f.into_raw();
            }
            if let Some(f) = self.release_fence.take() {
                let _ = f.into_raw();
            }
            if let Some(q) = self.queue.take() {
                let _ = q.into_raw();
            }
            if let Some(d) = self.device.take() {
                let _ = d.into_raw();
            }
            retire(std::mem::take(&mut self.handles));
            return;
        }
        self.lists.clear();
        for t in &mut self.textures {
            t.take();
        }
        self.content.take();
        self.release_fence.take();
        self.queue.take();
        self.device.take();
        retire(std::mem::take(&mut self.handles));
    }
}

/// A Direct3D 12 swap chain's capture: remade when its buffers change.
#[derive(Default)]
pub struct D3d12Frames {
    cap: Option<D3d12Capture>,
    /// Device, queue, frames and session setup (`epoch`) the capture was made for.
    made_for: (usize, usize, Kind, u64),
    /// Cached `swap` pointer when `QueryInterface(IDXGISwapChain3)` returned the exact
    /// same interface pointer (`raw == swap`), avoiding per-frame QI/`AddRef`/`Release`
    /// without pinning the swap chain's refcount or risking a tear-off UAF.
    /// Cleared when `swap` changes or on `reset()` (including `ResizeBuffers`).
    swap3_same_ptr: Option<usize>,
}

// SAFETY: `D3d12Frames` only holds `Send` D3D12 capture state synchronized behind a mutex.
unsafe impl Send for D3d12Frames {}

impl D3d12Frames {
    /// Active generation of this capture, if any.
    pub(in crate::video) fn generation(&self) -> Option<u32> {
        self.cap.as_ref().map(|c| c.generation)
    }

    fn reset(&mut self) {
        self.cap = None;
        self.swap3_same_ptr = None;
        self.made_for = (
            0,
            0,
            Kind {
                width: 0,
                height: 0,
                format: 0,
                color_space: 0,
            },
            0,
        );
    }

    /// Copies the buffer `swap` is about to present (its values in `color_space`), on
    /// `queue` of `device`.
    pub fn capture(&mut self, device: usize, queue: usize, swap: usize, color_space: u32) {
        let cur_epoch = epoch();
        let swap_matches = self.swap3_same_ptr == Some(swap);
        if !swap_matches {
            self.swap3_same_ptr = None;
        }
        let prepared = if self.made_for.0 == device
            && self.made_for.1 == queue
            && self.made_for.2.color_space == color_space
            && self.made_for.3 == cur_epoch
            && let Some(c) = self.cap.as_mut()
        {
            let Some(slot) = c.prepare_slot() else {
                if c.is_device_removed() {
                    log!(
                        "video: Direct3D 12 fence reported device removed (u64::MAX); tearing down capture"
                    );
                    self.reset();
                }
                return;
            };
            Some(slot)
        } else {
            None
        };
        let buffer = if swap_matches {
            // SAFETY: `swap` is a live COM interface pointer for this call, and a prior
            // `QueryInterface(IDXGISwapChain3)` returned this exact pointer (no tear-off).
            let Some(swap3) = (unsafe { ComRef::<IDXGISwapChain3>::from_raw(swap) }) else {
                self.swap3_same_ptr = None;
                return;
            };
            let index = swap3.current_back_buffer_index();
            let Some(buffer) = swap3.buffer::<ID3D12Resource>(index) else {
                return;
            };
            buffer
        } else {
            // SAFETY: `swap` is a live COM interface pointer borrowed for this call.
            let Some(swap_ref) = (unsafe { ComRef::<IUnknown>::from_raw(swap) }) else {
                return;
            };
            let Some(swap3) = swap_ref.query::<IDXGISwapChain3>() else {
                crate::log_throttled!(1, |_| log!(
                    "video: this Direct3D 12 swap chain has no IDXGISwapChain3; its frames can't be copied"
                ));
                return;
            };
            if swap3.as_raw() == swap {
                self.swap3_same_ptr = Some(swap);
            }
            // Keep owned `ComPtr<IDXGISwapChain3>` alive across both calls so tear-off
            // wrappers cannot be freed before `buffer` is retrieved.
            let index = swap3.current_back_buffer_index();
            let Some(buffer) = swap3.buffer::<ID3D12Resource>(index) else {
                return;
            };
            buffer
        };
        // Steady-state fast path: `made_for` and `swap` match, and D3D12 back-buffer
        // dimensions/format are immutable until `ResizeBuffers` (which resets `D3d12Frames`).
        if swap_matches
            && let Some((li, slot)) = prepared
            && let Some(c) = self.cap.as_mut()
        {
            let _ = c.capture_prepared(buffer.as_raw(), li, slot);
            if c.is_device_removed() {
                log!(
                    "video: Direct3D 12 fence reported device removed (u64::MAX); tearing down capture"
                );
                self.reset();
            }
            return;
        }
        let desc = buffer.desc();
        let (w, h, fmt) = (desc.width as u32, desc.height, typeless(desc.format));
        let kind = Kind {
            width: w,
            height: h,
            format: fmt,
            color_space,
        };
        // The queue too: copies go on the queue the frames are presented on.
        let want = (device, queue, kind, cur_epoch);
        let recreated = self.made_for != want;
        if recreated {
            let prev_gen = self.generation();
            self.cap = None;
            self.made_for = want;
            if desc.sample_count > 1 {
                log!(
                    "video: this Direct3D 12 swap chain is multisampled; the session shows the copy's window instead"
                );
            }
            if w > 0 && h > 0 && desc.sample_count <= 1 {
                self.cap = D3d12Capture::new(device, queue, w, h, fmt);
                if let Some(c) = &self.cap
                    && let (Some(tex), Some(&content), Some(&release)) = (
                        c.handles.get(..SLOTS),
                        c.handles.get(SLOTS),
                        c.handles.get(SLOTS + 1),
                    )
                {
                    report_replacing(prev_gen, c.generation, tex, content, release, kind, "d3d12");
                }
            }
        }
        if let Some(c) = self.cap.as_mut() {
            if !recreated && let Some((li, slot)) = prepared {
                let _ = c.capture_prepared(buffer.as_raw(), li, slot);
            } else {
                c.capture(buffer.as_raw());
            }
            if c.is_device_removed() {
                log!(
                    "video: Direct3D 12 fence reported device removed (u64::MAX); tearing down capture"
                );
                self.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn drop_skips_wait_when_set_event_on_completion_fails() {
        #[repr(C)]
        struct FakeFenceVtbl {
            _pad: [usize; 8],
            get_completed_value: unsafe extern "system" fn(usize) -> u64,
            set_event_on_completion: unsafe extern "system" fn(usize, u64, HANDLE) -> i32,
        }

        #[repr(C)]
        struct FakeFence {
            vtable: *const FakeFenceVtbl,
            set_event_calls: AtomicU32,
        }

        unsafe extern "system" fn get_completed_value(_this: usize) -> u64 {
            0
        }

        unsafe extern "system" fn set_event_on_completion(
            this: usize,
            _value: u64,
            _event: HANDLE,
        ) -> i32 {
            // SAFETY: `this` points to the live stack-allocated `FakeFence` in this test.
            let fence = unsafe { &*(this as *const FakeFence) };
            fence.set_event_calls.fetch_add(1, Ordering::AcqRel);
            -2147467259 // E_FAIL
        }

        static VTBL: FakeFenceVtbl = FakeFenceVtbl {
            _pad: [0; 8],
            get_completed_value,
            set_event_on_completion,
        };

        let fake = FakeFence {
            vtable: &VTBL,
            set_event_calls: AtomicU32::new(0),
        };
        // SAFETY: `fake` matches the `ID3D12Fence` vtable slots exercised by `D3d12Capture::drop`.
        let fence_ptr =
            unsafe { ComPtr::<ID3D12Fence>::from_raw((&fake as *const FakeFence) as usize) }
                .expect("non-null fake fence");
        let cap = D3d12Capture {
            lists: Vec::new(),
            textures: [const { None }; SLOTS],
            content: Some(fence_ptr),
            release_fence: None,
            queue: None,
            device: None,
            handles: Vec::new(),
            generation: 1,
            width: 64,
            height: 64,
            format: 87,
            value: 1,
            device_removed: false,
        };
        let start = Instant::now();
        drop(cap);
        assert_eq!(fake.set_event_calls.load(Ordering::Acquire), 1);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "D3d12Capture::drop stalled on failed SetEventOnCompletion"
        );
    }

    #[test]
    fn should_leak_on_drop_leaks_for_unsignaled_or_incomplete_fence() {
        assert!(should_leak_on_drop(0, None, true));
        assert!(should_leak_on_drop(5, Some(5), true));
        assert!(should_leak_on_drop(5, Some(4), false));
        assert!(!should_leak_on_drop(5, Some(5), false));
        assert!(!should_leak_on_drop(0, Some(0), false));
        assert!(!should_leak_on_drop(5, None, false));
    }
}
