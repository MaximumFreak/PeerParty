use std::time::{Duration, Instant};

use peerparty_base::com::d3d11::ID3D11Device;
use peerparty_base::com::{ComPtr, ComRef, IUnknown};
use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, SLOTS};
use windows_sys::Win32::System::Threading::ReleaseSemaphore;

use super::super::d3d11_ring::SharedD3d11Ring;
use super::super::d3d12_ring::SharedD3d12Ring;
use super::super::{
    Backend, DXGI_ERROR_INVALID_CALL, DXGI_PRESENT_TEST, DXGI_SWAP_EFFECT_SEQUENTIAL, E_FAIL,
    E_INVALIDARG, MAX_DIMENSION, S_OK, SLOT_WAIT_CAP_MS, VirtualSwapChainInner,
    d3d11_needs_copy_out, d3d11_zero_copy_pool, default_color_space, is_flip_swap_effect,
    is_supported_format, pick_cached_copy_slot, pick_next_slot_excluding, resolve_dimensions,
    supports_color_space, wait_for_free_slot,
};
use super::{
    D3d11DeviceVscExt, D3d12CommandQueueExt, D3d12DeviceVscExt, ID3D12CommandQueue, as_com,
};
use crate::video::capture;
use crate::video::com::ID3D12Device;
use crate::video::{d3d11, d3d12, frame};

struct D3d11PresentResult {
    pub_slot: usize,
    slot_pool: usize,
    exclude_slot: Option<usize>,
    update_copy_slot: bool,
    ring_info: Option<(u32, u64)>,
}

#[derive(Clone, Copy)]
struct PresentFrame {
    cur: usize,
    device_raw: usize,
    w: u32,
    h: u32,
    hdr10: bool,
    swap_effect: u32,
    buf_count: usize,
}

struct D3d11PresentState<'a> {
    ring: &'a mut Option<SharedD3d11Ring>,
    overlay: &'a mut Option<Option<d3d11::Renderer>>,
    last_returned_slot: &'a mut usize,
    has_returned_buffer: bool,
    get_buffer_called_since_present: &'a mut bool,
    cached_rtv: &'a mut bool,
    copy_slot: &'a mut usize,
}

fn present_d3d12(
    queue: &Option<ComPtr<ID3D12CommandQueue>>,
    ring: &mut Option<SharedD3d12Ring>,
    overlay: &mut Option<Option<d3d12::Renderer>>,
    frame_info: PresentFrame,
) -> Result<Option<(u32, u64)>, i32> {
    let PresentFrame {
        cur,
        device_raw,
        w,
        h,
        hdr10,
        ..
    } = frame_info;
    if let Some(f) = frame()
        && let Some(ring) = ring.as_ref()
        && let Some(target_res) = ring.textures.get(cur).and_then(Option::as_ref)
    {
        let q = queue.as_ref().map_or(0, ComPtr::as_raw);
        let renderer = overlay.get_or_insert_with(|| d3d12::Renderer::new_on_queue(device_raw, q));
        if let Some(r) = renderer.as_mut()
            && r.draw_resource(cur, target_res.as_raw(), w, h, &f, hdr10)
        {
            crate::video::drew("Direct3D 12");
        }
    }
    if let Some(ring) = ring.as_mut()
        && cur < SLOTS
        && let Some(content) = ring.content.as_ref()
        && let Some(q) = queue.as_ref()
    {
        let val = ring.last_signaled.wrapping_add(1);
        // ID3D12CommandQueue::Signal is slot 14 (zero CopyResource, zero command list).
        let hr = q.signal(content, val);
        if hr < 0 {
            // SAFETY: `device_raw` comes from `inner.device` kept alive under the lock for the
            // duration of this call; `ComRef` borrows without altering the refcount.
            let d12_dev = unsafe { ComRef::<ID3D12Device>::from_raw(device_raw) };
            if let Some(d12_dev) = d12_dev {
                let reason = d12_dev.device_removed_reason();
                if reason < 0 {
                    return Err(reason);
                }
            }
            return Err(hr);
        }
        ring.last_signaled = val;
        if capture::enabled() {
            capture::publish(ring.generation, cur, val);
        }
        return Ok(Some((ring.generation, ring.release_completed())));
    }
    Ok(None)
}

fn present_d3d11(
    state: D3d11PresentState<'_>,
    frame_info: PresentFrame,
) -> Result<D3d11PresentResult, i32> {
    let D3d11PresentState {
        ring,
        overlay,
        last_returned_slot,
        has_returned_buffer,
        get_buffer_called_since_present,
        cached_rtv,
        copy_slot,
    } = state;
    let PresentFrame {
        cur,
        device_raw,
        w,
        h,
        hdr10,
        swap_effect,
        buf_count,
    } = frame_info;
    let is_msaa = ring.as_ref().is_some_and(|r| r.msaa_backbuffer.is_some());
    if !is_msaa && has_returned_buffer && !*get_buffer_called_since_present && ring.is_some() {
        *cached_rtv = true;
    }
    let use_copy_out = !is_msaa
        && d3d11_needs_copy_out(swap_effect, *get_buffer_called_since_present, *cached_rtv);
    let mut exclude_slot = None;
    let mut update_copy_slot = false;
    let (slot_pool, pub_slot) = if is_msaa {
        (SLOTS, cur)
    } else if use_copy_out {
        exclude_slot = Some(*last_returned_slot);
        update_copy_slot = true;
        let pub_slot = if let Some(r) = ring.as_ref() {
            let snap = capture::ring_slot_snapshot(r.generation, r.release_completed());
            pick_cached_copy_slot(*copy_slot, *last_returned_slot, snap.compositor_live, |s| {
                snap.is_slot_busy(s)
            })
        } else {
            pick_cached_copy_slot(*copy_slot, *last_returned_slot, false, |_| false)
        };
        (SLOTS, pub_slot)
    } else {
        (d3d11_zero_copy_pool(swap_effect, buf_count as u32), cur)
    };
    let mut ring_info = None;
    if let Some(ring) = ring.as_mut()
        && pub_slot < SLOTS
    {
        if let Some(msaa) = ring.msaa_backbuffer.as_ref() {
            if let Some(dst_tex) = ring.textures.get(pub_slot).and_then(Option::as_ref) {
                ring.ctx
                    .resolve_subresource(dst_tex, 0, msaa, 0, ring.format);
            }
        } else if use_copy_out
            && let (Some(src_tex), Some(dst_tex)) = (
                ring.textures
                    .get(*last_returned_slot)
                    .and_then(Option::as_ref),
                ring.textures.get(pub_slot).and_then(Option::as_ref),
            )
            && src_tex != dst_tex
        {
            ring.ctx.copy_resource(dst_tex, src_tex);
        }
        if let Some(f) = frame()
            && let Some(tex) = ring.textures.get(pub_slot).and_then(Option::as_ref)
        {
            let renderer = overlay.get_or_insert_with(|| d3d11::Renderer::new(device_raw));
            if let Some(r) = renderer.as_mut()
                && let Some(rtv_slot) = ring.overlay_rtvs.get_mut(pub_slot)
            {
                if rtv_slot.is_none() {
                    *rtv_slot = r.rtv_for_tex_format(tex, ring.format);
                }
                if let Some(rtv) = rtv_slot.as_ref() {
                    r.hdr10 = hdr10;
                    r.draw_rtv(rtv, w, h, &f);
                    crate::video::drew("Direct3D 11");
                }
            }
        }
        if let Some(content) = ring.content.as_ref() {
            let val = ring.last_signaled.wrapping_add(1);
            let hr = ring.ctx4.signal(content, val);
            if hr < 0 {
                // SAFETY: `device_raw` comes from `inner.device` kept alive under the lock for
                // the duration of this call; `ComRef` borrows without altering the refcount.
                let d11_dev = unsafe { ComRef::<ID3D11Device>::from_raw(device_raw) };
                if let Some(d11_dev) = d11_dev {
                    let reason = d11_dev.device_removed_reason();
                    if reason < 0 {
                        return Err(reason);
                    }
                }
                return Err(hr);
            }
            ring.ctx.flush();
            ring.last_signaled = val;
            if capture::enabled() {
                capture::publish(ring.generation, pub_slot, val);
            }
            ring_info = Some((ring.generation, ring.release_completed()));
        }
    }
    *get_buffer_called_since_present = false;
    Ok(D3d11PresentResult {
        pub_slot,
        slot_pool,
        exclude_slot,
        update_copy_slot,
        ring_info,
    })
}

fn assign_slot(inner: &mut VirtualSwapChainInner, update_copy_slot: bool, next: usize) {
    if update_copy_slot {
        if let Backend::D3d11 { copy_slot, .. } = &mut inner.backend {
            *copy_slot = next;
        }
    } else {
        inner.current_slot = next;
    }
}

fn compute_vsync_sleep(
    inner: &mut VirtualSwapChainInner,
    should_pace: bool,
    sync_interval: u32,
) -> Duration {
    if !should_pace && sync_interval > 0 {
        let interval = Duration::from_micros(16_667 * u64::from(sync_interval.min(4)));
        let now = Instant::now();
        let sleep = match inner.last_vsync_at {
            Some(prev) => {
                let target = prev + interval;
                if target > now {
                    target - now
                } else {
                    Duration::ZERO
                }
            }
            None => Duration::ZERO,
        };
        inner.last_vsync_at = Some(now + sleep);
        sleep
    } else {
        inner.last_vsync_at = None;
        Duration::ZERO
    }
}

pub(super) fn present_impl(this: usize, sync_interval: u32, flags: u32) -> i32 {
    if flags & DXGI_PRESENT_TEST != 0 {
        return S_OK;
    }
    // SAFETY: Caller passes the COM `this` pointer from the `IDXGISwapChain4` vtable entry.
    let Some(com) = (unsafe { as_com(this) }) else {
        return E_INVALIDARG;
    };
    crate::video::presented();

    let (w, h, hwnd, api, report_vp, should_pace, fallback_sleep, waitable_sem, pending_wait) = {
        let mut inner = crate::sys::lock(&com.inner);
        let (w, h, hwnd) = (inner.desc.width, inner.desc.height, inner.hwnd);
        if w > 0 && h > 0 {
            crate::video::fullscreen::note_backbuffer_size(this, w, h);
            if crate::video::fullscreen::has_pending_resize() {
                crate::video::fullscreen::note_swapchain_present(this, w, h, hwnd);
            }
        }
        let api = inner.backend.api_name();
        let report_vp = inner.viewport_dirty;
        inner.ensure_reported();

        let cur = inner.current_slot;
        let hdr10 = inner.color_space == COLOR_SPACE_HDR10;
        let device_raw = inner.device.as_ref().map_or(0, ComPtr::as_raw);
        let swap_effect = inner.desc.swap_effect;
        let buf_count = (inner.desc.buffer_count as usize).clamp(1, SLOTS);
        let preserve_backbuffer =
            !inner.backend.is_d3d12() && swap_effect == DXGI_SWAP_EFFECT_SEQUENTIAL;

        let frame = PresentFrame {
            cur,
            device_raw,
            w,
            h,
            hdr10,
            swap_effect,
            buf_count,
        };
        let res = match &mut inner.backend {
            Backend::D3d12 {
                queue,
                ring,
                overlay,
            } => match present_d3d12(queue, ring, overlay, frame) {
                Ok(ring_info) => D3d11PresentResult {
                    pub_slot: cur,
                    slot_pool: buf_count,
                    exclude_slot: None,
                    update_copy_slot: false,
                    ring_info,
                },
                Err(hr) => return hr,
            },
            Backend::D3d11 {
                ring,
                overlay,
                last_returned_slot,
                has_returned_buffer,
                get_buffer_called_since_present,
                cached_rtv,
                copy_slot,
            } => match present_d3d11(
                D3d11PresentState {
                    ring,
                    overlay,
                    last_returned_slot,
                    has_returned_buffer: *has_returned_buffer,
                    get_buffer_called_since_present,
                    cached_rtv,
                    copy_slot,
                },
                frame,
            ) {
                Ok(r) => r,
                Err(hr) => return hr,
            },
        };

        inner.present_count = inner.present_count.wrapping_add(1);
        if res.update_copy_slot && !preserve_backbuffer {
            // Keep GetCurrentBackBufferIndex() strictly within 0..buf_count even when cached-RTV
            // copies ping-pong across the full 3-slot shared ring. For BitBlt SEQUENTIAL,
            // current_slot stays pinned to buffer 0's retained texture.
            inner.current_slot = (cur + 1) % buf_count;
        }
        let mut pending_wait = None;
        let should_pace = if let Some((generation, rel_done)) = res.ring_info {
            let snap = capture::ring_slot_snapshot(generation, rel_done);
            if let Some(next) = pick_next_slot_excluding(
                res.pub_slot,
                res.slot_pool,
                res.exclude_slot,
                snap.compositor_live,
                |s| snap.is_slot_busy(s),
            ) {
                assign_slot(&mut inner, res.update_copy_slot, next);
            } else {
                // Compositor is live and holding all other candidate slots (typically 2-buffer swapchain):
                // wait briefly outside the lock so we never deadlock or tear.
                let rel_fence = inner.backend.release_fence();
                pending_wait = Some((
                    res.pub_slot,
                    res.slot_pool,
                    res.exclude_slot,
                    res.update_copy_slot,
                    generation,
                    rel_fence,
                    inner.slot_event,
                ));
            }
            snap.pacing_wanted
        } else {
            let next = pick_next_slot_excluding(
                res.pub_slot,
                res.slot_pool,
                res.exclude_slot,
                false,
                |_| false,
            )
            .unwrap_or((res.pub_slot + 1) % res.slot_pool);
            assign_slot(&mut inner, res.update_copy_slot, next);
            capture::pacing_wanted()
        };

        inner.viewport_dirty = false;
        let fallback_sleep = compute_vsync_sleep(&mut inner, should_pace, sync_interval);
        (
            w,
            h,
            hwnd,
            api,
            report_vp,
            should_pace,
            fallback_sleep,
            inner.waitable_sem,
            pending_wait,
        )
    };
    crate::video::note_higher_layer_present(hwnd, api);
    if report_vp {
        crate::video::report_viewport(w, h, hwnd, api);
    }

    if let Some((
        pub_slot,
        slot_pool,
        exclude_slot,
        update_copy_slot,
        generation,
        rel_fence,
        slot_event,
    )) = pending_wait
    {
        let chosen = wait_for_free_slot(
            pub_slot,
            slot_pool,
            exclude_slot,
            generation,
            rel_fence.as_ref(),
            slot_event,
            Duration::from_millis(SLOT_WAIT_CAP_MS),
        );
        drop(rel_fence);
        let next = chosen.unwrap_or_else(|| {
            pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, false, |_| false)
                .unwrap_or((pub_slot + 1) % slot_pool)
        });
        let mut inner = crate::sys::lock(&com.inner);
        if inner.backend.current_generation() == Some(generation) {
            assign_slot(&mut inner, update_copy_slot, next);
        }
    }

    if should_pace {
        capture::pace();
    } else if fallback_sleep > Duration::ZERO {
        std::thread::sleep(fallback_sleep);
    }

    if !waitable_sem.is_null() {
        // SAFETY: `waitable_sem` is a valid Win32 semaphore handle owned by `com.inner` (or null,
        // guarded above); releasing count 1 with null previous-count pointer is safe.
        unsafe { ReleaseSemaphore(waitable_sem, 1, std::ptr::null_mut()) };
    }
    S_OK
}

pub(super) fn resize_impl(
    this: usize,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: u32,
    flags: u32,
    queues: *const usize,
) -> i32 {
    // SAFETY: Caller passes the COM `this` pointer from the `IDXGISwapChain4` vtable entry.
    let Some(com) = (unsafe { as_com(this) }) else {
        return E_INVALIDARG;
    };
    let mut old_d3d12_ring: Option<SharedD3d12Ring> = None;
    let mut old_d3d11_ring: Option<SharedD3d11Ring> = None;
    let (resolved_w, resolved_h, hwnd) = {
        let mut inner = crate::sys::lock(&com.inner);
        let new_count = if buffer_count == 0 {
            inner.desc.buffer_count
        } else {
            buffer_count
        };
        let min_count = if inner.backend.is_d3d12() || is_flip_swap_effect(inner.desc.swap_effect) {
            2
        } else {
            1
        };
        if !(min_count..=SLOTS as u32).contains(&new_count) {
            return DXGI_ERROR_INVALID_CALL;
        }
        let Some((rw, rh)) = resolve_dimensions(inner.hwnd, width, height).or_else(|| {
            (inner.desc.width > 0 && inner.desc.height > 0)
                .then_some((inner.desc.width, inner.desc.height))
        }) else {
            return DXGI_ERROR_INVALID_CALL;
        };
        if !(1..=MAX_DIMENSION).contains(&rw) || !(1..=MAX_DIMENSION).contains(&rh) {
            return DXGI_ERROR_INVALID_CALL;
        }
        let fmt = if new_format == 0 {
            inner.desc.format
        } else {
            new_format
        };
        if !is_supported_format(fmt) {
            return DXGI_ERROR_INVALID_CALL;
        }
        let keep_win = crate::video::fullscreen::keep_windowed();
        let eff_flags = crate::video::fullscreen::keep_flags(flags, keep_win);
        let device_raw = inner.device.as_ref().map_or(0, ComPtr::as_raw);
        let usage = inner.desc.buffer_usage;
        let sample_count = inner.desc.sample_count;
        let sample_quality = inner.desc.sample_quality;

        let prev_gen = inner.backend.current_generation();
        // Allocate the new ring before mutating queue/overlay state so a failure leaves
        // the existing swapchain intact.
        match &mut inner.backend {
            Backend::D3d12 {
                queue,
                ring,
                overlay,
            } => {
                // SAFETY: `device_raw` comes from `inner.device` kept alive under the lock.
                let dev_ref = unsafe { ComRef::<ID3D12Device>::from_raw(device_raw) };
                let Some(dev_ref) = dev_ref else {
                    return E_FAIL;
                };
                let Some(new_ring) = SharedD3d12Ring::new(&dev_ref, rw, rh, fmt, usage) else {
                    return E_FAIL;
                };
                // Release overlay wrappers before dropping the old backbuffers.
                if let Some(Some(r)) = overlay {
                    r.release_buffers();
                }
                if !queues.is_null() {
                    // SAFETY: `ResizeBuffers1` specifies `queues` points to at least one queue
                    // pointer when non-null.
                    let first_q = unsafe { *queues };
                    // SAFETY: `first_q` is a caller-supplied COM `IUnknown*` valid for the call.
                    let q_ref = unsafe { ComRef::<IUnknown>::from_raw(first_q) };
                    if let Some(q_ref) = q_ref
                        && let Some(q) = q_ref.query::<ID3D12CommandQueue>()
                        && queue.as_ref() != Some(&q)
                    {
                        let q_raw = q.as_raw();
                        *queue = Some(q);
                        *overlay = None;
                        d3d12::note_swap(this, q_raw);
                    }
                }
                // Swap out old ring and drop after releasing `com.inner` (wait_fence_idle can block).
                old_d3d12_ring = ring.replace(new_ring);
            }
            Backend::D3d11 {
                ring,
                last_returned_slot,
                has_returned_buffer,
                get_buffer_called_since_present,
                cached_rtv,
                copy_slot,
                ..
            } => {
                // SAFETY: `device_raw` comes from `inner.device` kept alive under the lock.
                let dev_ref = unsafe { ComRef::<ID3D11Device>::from_raw(device_raw) };
                let Some(dev_ref) = dev_ref else {
                    return E_FAIL;
                };
                let Some(new_ring) = SharedD3d11Ring::new(
                    &dev_ref,
                    rw,
                    rh,
                    fmt,
                    usage,
                    sample_count,
                    sample_quality,
                ) else {
                    return E_FAIL;
                };
                // Swap out old ring and drop after releasing `com.inner` (wait_fence_idle can block).
                old_d3d11_ring = ring.replace(new_ring);
                *last_returned_slot = 0;
                *has_returned_buffer = false;
                *get_buffer_called_since_present = false;
                *cached_rtv = false;
                *copy_slot = 1 % SLOTS;
            }
        }

        if capture::typeless(fmt) != capture::typeless(inner.desc.format)
            || !supports_color_space(fmt, inner.color_space)
        {
            inner.color_space = default_color_space(fmt);
        }

        inner.desc.buffer_count = new_count;
        inner.desc.width = rw;
        inner.desc.height = rh;
        inner.desc.format = fmt;
        inner.desc.flags = eff_flags;
        inner.source_size = (rw, rh);
        inner.current_slot = 0;
        inner.reported_epoch = 0;
        inner.viewport_dirty = true;
        inner.ensure_reported_replacing(prev_gen);
        (rw, rh, inner.hwnd)
    };
    drop((old_d3d12_ring, old_d3d11_ring));

    if width > 0 && height > 0 {
        crate::video::fullscreen::note_backbuffer_size(this, resolved_w, resolved_h);
        crate::video::fullscreen::note_requested(this, resolved_w, resolved_h, hwnd, "DXGI");
    } else {
        crate::video::fullscreen::cancel_pending_resize(this);
    }
    S_OK
}
