//! Runtime state, swap chain lifecycle eviction, and overlay drawer selection for DXGI.

use std::sync::atomic::Ordering;

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::ID3D11Device;

use super::capture::{self, D3d11Capture, D3d12Frames};
use super::com::{DxgiSwapChainExt, ID3D12Device, IDXGISwapChain};
use super::dxgi_tables::{DxgiState, SwapStateTable};
use super::{d3d11, d3d12};
use crate::log;
use crate::sys::lock_order::{LockLevel, lock_ordered};

pub(super) static STATE: DxgiState = DxgiState::new();

/// The swap chain's device, by API (its reference held by the `State`'s `HeldDevice`).
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    D3d11(usize),
    D3d12(usize),
    /// Neither (Direct3D 10): nothing drawn or copied.
    Other,
}

pub(super) enum Drawer {
    D3d11(d3d11::Renderer),
    D3d12(d3d12::Renderer),
    /// It couldn't be made: not tried again for this swap chain.
    None,
}

/// Owned COM reference to the swap chain's underlying device.
pub(super) enum HeldDevice {
    D3d11(ComPtr<ID3D11Device>),
    D3d12(ComPtr<ID3D12Device>),
    Other,
}

impl HeldDevice {
    fn kind(&self) -> Kind {
        match self {
            Self::D3d11(dev) => Kind::D3d11(dev.as_raw()),
            Self::D3d12(dev) => Kind::D3d12(dev.as_raw()),
            Self::Other => Kind::Other,
        }
    }
}

/// One swap chain's drawing and copying. Its device is held, so a swap chain made later
/// at a released one's address (with another device) can't be taken for it with a device
/// that's gone: the device is compared too.
pub(super) struct State {
    pub(super) swap: usize,
    pub(super) epoch: u64,
    pub(super) resize_gen: u64,
    pub(super) in_present: u32,
    pub(super) window: usize,
    pub(super) kind: Kind,
    /// Made the first time the overlay is drawn.
    pub(super) drawer: Option<Drawer>,
    pub(super) capture11: D3d11Capture,
    pub(super) capture12: D3d12Frames,
    /// Last: let go after everything made on it.
    pub(super) _device: HeldDevice,
}

/// Collects active D3D11/D3D12 capture ring generations from evicted swap chain states.
pub(super) fn collect_generations(states: &[State]) -> Vec<u32> {
    let mut generations = Vec::new();
    for s in states {
        if let Some(g) = s.capture11.generation() {
            generations.push(g);
        }
        if let Some(g) = s.capture12.generation() {
            generations.push(g);
        }
    }
    generations
}

/// Evicts any swap chains whose destruction callback couldn't acquire `STATE.states`
/// immediately. Must be called outside `STATE.states` and `STATE.color_spaces`.
pub(super) fn drain_pending_evicts() {
    let pending = STATE.take_pending_evicts();
    let pending_cs = STATE.take_pending_cs_evicts();
    if pending.is_empty() && pending_cs.is_empty() {
        return;
    }
    let (removed, evicted_swaps, dead_devs) = if pending.is_empty() {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        let mut removed = Vec::with_capacity(pending.len());
        let mut evicted_swaps = Vec::with_capacity(pending.len());
        let mut dead_devs = Vec::new();
        for &(swap, epoch) in &pending {
            if epoch != 0 && st.peek_mut(swap).is_some_and(|s| s.epoch != epoch) {
                continue;
            }
            if let Some(s) = st.remove(swap) {
                if let Kind::D3d12(dev) = s.kind
                    && !st.any(|other| other.kind == Kind::D3d12(dev))
                    && !dead_devs.contains(&dev)
                {
                    dead_devs.push(dev);
                }
                evicted_swaps.push(swap);
                removed.push(s);
            } else if epoch == 0 {
                evicted_swaps.push(swap);
            }
        }
        (removed, evicted_swaps, dead_devs)
    };
    if !removed.is_empty() {
        let count = removed.len();
        let generations = collect_generations(&removed);
        capture::clear_surface_for(&generations);
        drop(removed);
        log!("video: DXGI swap chain destroyed: released {count} swap chain state(s)");
    }
    for swap in evicted_swaps {
        STATE.forget_color_space(swap);
        d3d12::forget_swap(swap);
    }
    for (swap, max_gen) in pending_cs {
        STATE.forget_color_space_if_older(swap, max_gen);
    }
    for dev in dead_devs {
        d3d12::forget_device(dev);
    }
}

/// Evicts `swap`'s tracked runtime state (dropping COM refs outside `STATE.states`).
/// Returns `(evicted, dead_d3d12_device)` when `swap` was the last tracked swap chain
/// on a D3D12 device.
pub(super) fn evict_swap_state(swap: usize) -> (bool, Option<usize>) {
    drain_pending_evicts();
    if swap == 0 {
        return (false, None);
    }
    let (removed, dead_dev) = {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        let removed = st.remove(swap);
        let dead_dev = removed.as_ref().and_then(|s| match s.kind {
            Kind::D3d12(dev) if !st.any(|other| other.kind == Kind::D3d12(dev)) => Some(dev),
            _ => None,
        });
        (removed, dead_dev)
    };
    let evicted = if let Some(s) = removed {
        let generations = collect_generations(std::slice::from_ref(&s));
        capture::clear_surface_for(&generations);
        // Drop outside `STATE.states` so COM Release and D3d12Capture fence waits never run
        // while holding the lock (or risk re-entrant destruction callback deadlocks).
        drop(s);
        true
    } else {
        false
    };
    (evicted, dead_dev)
}

/// Non-blocking eviction invoked from `ID3DDestructionNotifier` when a swap chain's COM
/// refcount hits zero. Uses `try_lock()` and drops `State` outside the lock so it can
/// never deadlock if invoked re-entrantly on a thread already holding `STATE`.
/// When `epoch != 0`, skips eviction if a newer swap chain already occupies `swap`.
pub(super) fn evict_swap_nonblocking(swap: usize, epoch: u64) {
    if swap == 0 {
        return;
    }
    let (removed, dead_dev, skip_side_tables, max_cs_gen) = if let Some(mut st) =
        STATE.states.try_lock()
    {
        if epoch != 0 && st.peek_mut(swap).is_some_and(|s| s.epoch != epoch) {
            (None, None, true, 0)
        } else {
            let max_cs_gen = STATE.current_cs_gen();
            let removed = st.remove(swap);
            let dead_dev = removed.as_ref().and_then(|s| match s.kind {
                Kind::D3d12(dev) if !st.any(|other| other.kind == Kind::D3d12(dev)) => Some(dev),
                _ => None,
            });
            (removed, dead_dev, false, max_cs_gen)
        }
    } else {
        STATE.queue_pending_evict(swap, epoch);
        (None, None, true, 0)
    };
    if skip_side_tables {
        return;
    }
    if STATE.has_color_spaces.load(Ordering::Acquire) {
        if let Some(mut table) = STATE.color_spaces.try_lock() {
            if table.forget_if_older(swap, max_cs_gen)
                && STATE.cs_last_swap.load(Ordering::Relaxed) == swap
            {
                STATE.write_cs_cache(0, 0);
            }
            STATE
                .has_color_spaces
                .store(!table.is_empty(), Ordering::Release);
        } else {
            STATE.queue_pending_cs_evict(swap, max_cs_gen);
        }
    }
    if let Some(s) = removed {
        let generations = collect_generations(std::slice::from_ref(&s));
        capture::clear_surface_for(&generations);
        drop(s);
        log!("video: DXGI swap chain 0x{swap:x} destroyed: released 1 swap chain state(s)");
    }
    d3d12::forget_swap(swap);
    if let Some(dev) = dead_dev {
        d3d12::forget_device(dev);
    }
}

/// Swap chain `swap` was made or retired: evict any stale runtime state and colour space
/// from an earlier swap chain at the same address.
pub(in crate::video) fn forget(swap: usize) {
    let _ = evict_swap_state(swap);
    STATE.forget_color_space(swap);
}

pub(super) fn note_color_space(swap: usize, space: u32) {
    STATE.note_color_space(swap, space);
}

/// How `swap`'s frames (in `format`) are encoded: what the game set, else scRGB for a
/// float swap chain (what Windows takes those as) and sRGB for the rest.
pub(in crate::video) fn color_space(swap: usize, format: u32) -> u32 {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB};
    if let Some(c) = STATE.lookup_color_space(swap) {
        return c;
    }
    if capture::typeless(format) == 9 {
        COLOR_SPACE_SCRGB
    } else {
        COLOR_SPACE_SRGB
    }
}

/// Releases all swap chain states, capture rings, overlay drawers and D3D12 queue refs
/// owned by `hwnd` when that window is destroyed, so PeerParty drops its COM refs before
/// the game tears down its device and the compositor stops waiting on its shared fences.
pub(in crate::video) fn window_destroyed(hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    super::super::forget_higher_layer(hwnd);
    STATE.viewport_dirty.store(true, Ordering::Release);
    drain_pending_evicts();
    let released_virtual = super::super::virtual_swapchain::window_destroyed(hwnd);
    let (removed, dead_d3d12_devs) = {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        let removed = st.remove_where(|s| s.window == hwnd);
        if removed.is_empty() {
            return released_virtual;
        }
        let mut dead_devs = Vec::new();
        for s in &removed {
            if let Kind::D3d12(dev) = s.kind
                && !dead_devs.contains(&dev)
                && !st.any(|other| other.kind == Kind::D3d12(dev))
            {
                dead_devs.push(dev);
            }
        }
        (removed, dead_devs)
    };
    // Tell the host before draining/releasing locally so the compositor starts dropping
    // its opened handles to this window's shared textures and fences without disturbing
    // surviving swap chains owned by other windows.
    let generations = collect_generations(&removed);
    capture::clear_surface_for(&generations);
    let count = removed.len();
    let swaps: Vec<usize> = removed.iter().map(|s| s.swap).collect();
    // Drop outside STATES: D3d12Capture::drop waits briefly for its last copy fence and
    // releases COM objects.
    drop(removed);
    for swap in swaps {
        forget(swap);
        super::super::fullscreen::forget_swap(swap);
        d3d12::forget_swap(swap);
    }
    for dev in dead_d3d12_devs {
        d3d12::forget_device(dev);
    }
    log!("video: window 0x{hwnd:x} destroyed: released {count} swap chain state(s)");
    true
}

/// `swap`'s device by API, and its owned COM reference.
fn kind_of(swap: &ComPtr<IDXGISwapChain>) -> (Kind, HeldDevice) {
    if let Some(dev) = swap.device_d3d11() {
        let held = HeldDevice::D3d11(dev);
        (held.kind(), held)
    } else if let Some(dev) = swap.device_d3d12() {
        let held = HeldDevice::D3d12(dev);
        (held.kind(), held)
    } else {
        (Kind::Other, HeldDevice::Other)
    }
}

/// `swap`'s state (looked up in O(log N) and marked most recently used, or created).
pub(super) fn state_for<'a>(
    st: &'a mut SwapStateTable<State>,
    swap_ref: &ComPtr<IDXGISwapChain>,
    window: usize,
    evicted: &mut Vec<State>,
    register_notifier: &mut Option<u64>,
) -> &'a mut State {
    let swap = swap_ref.as_raw();
    let existing_kind = st.peek_mut(swap).map(|s| s.kind);
    let replacement = match existing_kind {
        Some(cached_kind) => {
            // Fast path: check the cached device kind first so D3D12 doesn't pay a failing
            // `IID_ID3D11DEVICE` QI every frame.
            let same_device = match cached_kind {
                Kind::D3d11(dev) => swap_ref.device_d3d11().is_some_and(|d| d.as_raw() == dev),
                Kind::D3d12(dev) => swap_ref.device_d3d12().is_some_and(|d| d.as_raw() == dev),
                Kind::Other => false,
            };
            if same_device {
                None
            } else {
                let (kind, held) = kind_of(swap_ref);
                if cached_kind == kind {
                    None
                } else {
                    log!(
                        "video: a swap chain made where a released one was (another device): its drawing and copying start over"
                    );
                    Some((kind, held, false))
                }
            }
        }
        None => {
            let (kind, held) = kind_of(swap_ref);
            Some((kind, held, true))
        }
    };
    if let Some((kind, held, is_new)) = replacement {
        let epoch = STATE.next_swap_epoch();
        *register_notifier = Some(epoch);
        let was_one = is_new && st.len() == 1;
        let s = st.insert(
            swap,
            State {
                swap,
                epoch,
                resize_gen: 0,
                in_present: 0,
                window,
                kind,
                drawer: None,
                capture11: D3d11Capture::default(),
                capture12: D3d12Frames::default(),
                _device: held,
            },
            evicted,
        );
        if was_one {
            log!(
                "video: the game presents more than one swap chain; each keeps its own drawing and copying"
            );
        }
        s
    } else {
        let s = st.touch_or_insert(
            swap,
            || {
                let epoch = STATE.next_swap_epoch();
                *register_notifier = Some(epoch);
                let (kind, held) = kind_of(swap_ref);
                State {
                    swap,
                    epoch,
                    resize_gen: 0,
                    in_present: 0,
                    window,
                    kind,
                    drawer: None,
                    capture11: D3d11Capture::default(),
                    capture12: D3d12Frames::default(),
                    _device: held,
                }
            },
            evicted,
        );
        if window != 0 {
            s.window = window;
        }
        s
    }
}

/// The overlay's drawer for `s`, made the first time. None while a Direct3D 12 game's
/// queue isn't known: neither the one its swap chain was made on nor one it submitted on
/// (its ExecuteCommandLists hook is deferred via `need_d3d12_install` so detour arming
/// runs after `STATE.states` is dropped).
pub(super) fn drawer<'a>(
    kind: Kind,
    swap: usize,
    slot: &'a mut Option<Drawer>,
    need_d3d12_install: &mut bool,
) -> Option<&'a mut Drawer> {
    // The swap chain moved to another queue (ResizeBuffers1) or a presenting direct queue
    // was later observed during `IN_PRESENT`: redraw on that one now.
    if let Some(Drawer::D3d12(r)) = slot.as_ref()
        && d3d12::swap_queue(swap)
            .or_else(|| match kind {
                Kind::D3d12(dev) => d3d12::queue_of(dev),
                _ => None,
            })
            .is_some_and(|q| q.raw() != r.queue)
    {
        *slot = None;
    }
    if slot.is_none()
        && let Kind::D3d12(dev) = kind
        && d3d12::swap_queue(swap).is_none()
        && !d3d12::queue_known(dev)
    {
        *need_d3d12_install = true;
        return None;
    }
    Some(slot.get_or_insert_with(|| {
        match kind {
            Kind::D3d11(dev) => d3d11::Renderer::new(dev)
                .map(Drawer::D3d11)
                .unwrap_or(Drawer::None),
            Kind::D3d12(dev) => d3d12::Renderer::new(dev, swap)
                .map(Drawer::D3d12)
                .unwrap_or(Drawer::None),
            Kind::Other => Drawer::None,
        }
    }))
}
