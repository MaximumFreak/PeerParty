//! Runtime state, swap chain lifecycle eviction, and overlay drawer selection for DXGI.

use std::sync::atomic::Ordering;

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::ID3D11Device;

use super::super::capture::{self, D3d11Capture, D3d12Frames};
use super::super::com::{self, DxgiSwapChainExt, ID3D12Device, IDXGISwapChain};
use super::super::{d3d11, d3d12};
use super::dxgi_tables::SwapStateTable;
use crate::log;
use crate::sys::lock_order::{LockLevel, lock_ordered};

pub(super) type DxgiState = super::dxgi_tables::DxgiState<State>;

pub(super) static STATE: DxgiState = DxgiState::new();

thread_local! {
    /// Inside `early_hooks` or `install`: our own throwaway factory/device creation
    /// passes straight through the early-entry detours.
    pub(super) static EARLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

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
    /// True once `ID3DDestructionNotifier` succeeded for this swap chain epoch.
    pub(super) notifier_registered: bool,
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
        STATE.sync_has_states(&st);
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
        STATE.sync_has_states(&st);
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
            STATE.sync_has_states(&st);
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
        STATE.sync_has_states(&st);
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
        STATE.forget_color_space(swap);
        super::super::fullscreen::forget_swap(swap);
        d3d12::forget_swap(swap);
    }
    for dev in dead_d3d12_devs {
        d3d12::forget_device(dev);
    }
    log!("video: window 0x{hwnd:x} destroyed: released {count} swap chain state(s)");
    true
}

/// Queries `swap`'s underlying device outside `STATE.states` so `GetDevice` and any
/// temporary COM `Release` never run while holding `LockLevel::Video`. When `hint` is
/// `Some(Kind::D3d12(_))`, checks D3D12 first so D3D12 games avoid a failing D3D11 QI.
pub(super) fn query_device(swap: &ComPtr<IDXGISwapChain>, hint: Option<Kind>) -> HeldDevice {
    match hint {
        Some(Kind::D3d12(_)) => {
            if let Some(dev) = swap.device_d3d12() {
                HeldDevice::D3d12(dev)
            } else if let Some(dev) = swap.device_d3d11() {
                HeldDevice::D3d11(dev)
            } else {
                HeldDevice::Other
            }
        }
        _ => {
            if let Some(dev) = swap.device_d3d11() {
                HeldDevice::D3d11(dev)
            } else if let Some(dev) = swap.device_d3d12() {
                HeldDevice::D3d12(dev)
            } else {
                HeldDevice::Other
            }
        }
    }
}

/// `swap`'s state (looked up in O(log N) and marked most recently used, or created).
/// Returns any unused `HeldDevice` so the caller drops its COM reference outside `STATE.states`.
pub(super) fn state_for<'a>(
    st: &'a mut SwapStateTable<State>,
    swap: usize,
    held: HeldDevice,
    window: usize,
    evicted: &mut Vec<State>,
    register_notifier: &mut Option<u64>,
) -> (&'a mut State, Option<HeldDevice>) {
    let kind = held.kind();
    let existing_kind = st.peek_mut(swap).map(|s| s.kind);
    let replace = match existing_kind {
        Some(cached_kind) if cached_kind == kind => None,
        Some(_) => {
            log!(
                "video: a swap chain made where a released one was (another device): its drawing and copying start over"
            );
            Some(false)
        }
        None => Some(true),
    };
    if let Some(is_new) = replace {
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
                notifier_registered: false,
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
        STATE.sync_has_states(st);
        (s, None)
    } else {
        let mut held_opt = Some(held);
        let s = st.touch_or_insert(
            swap,
            || {
                let epoch = STATE.next_swap_epoch();
                *register_notifier = Some(epoch);
                State {
                    swap,
                    epoch,
                    resize_gen: 0,
                    in_present: 0,
                    window,
                    kind,
                    notifier_registered: false,
                    drawer: None,
                    capture11: D3d11Capture::default(),
                    capture12: D3d12Frames::default(),
                    _device: held_opt.take().unwrap_or(HeldDevice::Other),
                }
            },
            evicted,
        );
        if window != 0 {
            s.window = window;
        }
        STATE.sync_has_states(st);
        (s, held_opt)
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

type DestructionCallback = unsafe extern "system" fn(*mut std::ffi::c_void);

com::com_interfaces! {
    /// `ID3DDestructionNotifier` (`{a06eb39a-50da-425b-8c31-4eecd6c270f3}`).
    struct ID3DDestructionNotifier = peerparty_base::com::Guid(
        0xa06e_b39a,
        0x50da,
        0x425b,
        [0x8c, 0x31, 0x4e, 0xec, 0xd6, 0xc2, 0x70, 0xf3],
    );
}

struct SwapDestructionToken {
    swap: usize,
    epoch: u64,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn swap_destroyed_callback(data: *mut std::ffi::c_void) {
        if data.is_null() {
            return;
        }
        // SAFETY: `data` was allocated with `Box::into_raw` in `register_swap_destruction_notifier`
        // and transferred to this one-shot COM destruction callback.
        let token = unsafe { Box::from_raw(data.cast::<SwapDestructionToken>()) };
        let _ = std::panic::catch_unwind(|| evict_swap_nonblocking(token.swap, token.epoch));
    }
}

/// Registers an `ID3DDestructionNotifier` callback on `swap_ref` so its tracked state
/// and colour space are evicted automatically when the swap chain is destroyed, without
/// holding a COM reference to the swap chain. Pairs the raw address with `epoch` so
/// address reuse before the callback fires cannot evict a newer swap chain.
/// Must be called outside `STATE.states`.
/// Returns `true` when COM accepted registration.
pub(super) fn register_swap_destruction_notifier(
    swap_ref: &ComPtr<IDXGISwapChain>,
    epoch: u64,
) -> bool {
    let Some(notifier) = swap_ref.query::<ID3DDestructionNotifier>() else {
        return false;
    };
    let token = Box::into_raw(Box::new(SwapDestructionToken {
        swap: swap_ref.as_raw(),
        epoch,
    }));
    let mut callback_id = 0u32;
    let hr: i32 = com::com_call!(
        notifier.as_raw(),
        3,
        (
            swap_destroyed_callback as DestructionCallback => DestructionCallback,
            token.cast::<std::ffi::c_void>() => *mut std::ffi::c_void,
            &mut callback_id => *mut u32,
        ) -> i32
    );
    if hr < 0 {
        // SAFETY: Registration failed so COM never took ownership of `token`.
        unsafe { drop(Box::from_raw(token)) };
        return false;
    }
    true
}

/// RAII guard that restores resources taken out of `states` during `on_present` and
/// decrements `State::in_present` even if drawing or capture panics.
pub(super) struct PresentRestoreGuard<'a> {
    state: &'a DxgiState,
    swap: usize,
    epoch: u64,
    resize_gen: u64,
    pub(super) drawer: Option<Drawer>,
    pub(super) cap11: D3d11Capture,
    pub(super) cap12: D3d12Frames,
}

impl<'a> PresentRestoreGuard<'a> {
    pub(super) fn new(
        state: &'a DxgiState,
        swap: usize,
        epoch: u64,
        resize_gen: u64,
        drawer: Option<Drawer>,
        cap11: D3d11Capture,
        cap12: D3d12Frames,
    ) -> Self {
        Self {
            state,
            swap,
            epoch,
            resize_gen,
            drawer,
            cap11,
            cap12,
        }
    }
}

impl Drop for PresentRestoreGuard<'_> {
    fn drop(&mut self) {
        restore_present_state(
            self.state,
            self.swap,
            self.epoch,
            self.resize_gen,
            self.drawer.take(),
            std::mem::take(&mut self.cap11),
            std::mem::take(&mut self.cap12),
        );
    }
}

/// Waits briefly for any in-flight `on_present` call on `swap` to return its resources
/// (and drop any borrowed back-buffer refs), bumps `resize_gen`, and takes the drawer out
/// so COM `Release` and `ID3D11DeviceContext::Flush()` run outside `STATE.states` before
/// DXGI runs `ResizeBuffers` / `ResizeBuffers1`.
pub(super) fn prepare_resize(state: &DxgiState, swap: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut spins = 0u32;
    loop {
        let mut st = lock_ordered(&state.states, LockLevel::Video, "video.dxgi.states");
        let Some(s) = st.peek_mut(swap) else {
            return;
        };
        if s.in_present == 0 || std::time::Instant::now() >= deadline {
            s.resize_gen = s.resize_gen.wrapping_add(1);
            let stale = s.drawer.take();
            drop(st);
            // `d3d12::Renderer::drop` calls `release_buffers()` (`buffers.clear()` + `flush()`).
            drop(stale);
            return;
        }
        drop(st);
        if spins < 16 {
            spins += 1;
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// Restores resources taken out of `states` during `on_present`, dropping any stale or
/// evicted resources (and clearing their capture surface generations) outside the lock.
pub(super) fn restore_present_state(
    state: &DxgiState,
    swap: usize,
    epoch: u64,
    resize_gen: u64,
    mut my_drawer: Option<Drawer>,
    mut my_cap11: D3d11Capture,
    mut my_cap12: D3d12Frames,
) {
    let (stale_d, stale_c11, stale_c12, clear_gens) = {
        let mut st = lock_ordered(&state.states, LockLevel::Video, "video.dxgi.states");
        if let Some(s) = st.peek_mut(swap)
            && s.epoch == epoch
        {
            s.in_present = s.in_present.saturating_sub(1);
            let sd = if s.drawer.is_none() && s.resize_gen == resize_gen {
                s.drawer = my_drawer.take();
                None
            } else {
                my_drawer.take()
            };
            let sc11 = if s.capture11.generation().is_none() {
                s.capture11 = std::mem::take(&mut my_cap11);
                None
            } else {
                Some(std::mem::take(&mut my_cap11))
            };
            let sc12 = if s.capture12.generation().is_none() {
                s.capture12 = std::mem::take(&mut my_cap12);
                None
            } else {
                Some(std::mem::take(&mut my_cap12))
            };
            (sd, sc11, sc12, Vec::new())
        } else {
            let mut gens = Vec::new();
            gens.extend(my_cap11.generation());
            gens.extend(my_cap12.generation());
            (my_drawer, Some(my_cap11), Some(my_cap12), gens)
        }
    };
    if !clear_gens.is_empty() {
        capture::clear_surface_for(&clear_gens);
    }
    drop((stale_d, stale_c11, stale_c12));
}
