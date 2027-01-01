//! DXGI swap-chain and factory fullscreen hooks (`SetFullscreenState`,
//! `GetFullscreenState`, `ResizeTarget`, `MakeWindowAssociation`, `CreateSwapChain`,
//! `CreateSwapChainForHwnd`, `CreateSwapChainForComposition`).

use std::sync::atomic::Ordering;

use peerparty_base::com::{ComPtr, ComRef};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::video::com::{
    DxgiFactory2Ext, DxgiFactoryExt, DxgiSwapChainExt, IDXGIFactory, IDXGIFactory2, IDXGISwapChain,
};
use crate::video::dxgi::SwapChainDesc;

use super::fit::note_requested;
use super::output::{ModeDesc, install_dxgi_output};
use super::state::{
    STATE, keep_windowed, note_backbuffer_size, told, told_alt_enter, told_composition, wanted,
};
use super::{S_OK, arm};

use crate::video::E_FAIL;
pub(super) const DXGI_ERROR_UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;

type SetFullscreen = unsafe extern "system" fn(usize, i32, usize) -> i32;
type GetFullscreen = unsafe extern "system" fn(usize, *mut i32, *mut usize) -> i32;
type ResizeTarget = unsafe extern "system" fn(usize, usize) -> i32;
type MakeWindowAssociation = unsafe extern "system" fn(usize, usize, u32) -> i32;
type CreateSwapChain =
    unsafe extern "system" fn(usize, usize, *mut SwapChainDesc, *mut usize) -> i32;
type CreateForHwnd = unsafe extern "system" fn(
    usize,
    usize,
    usize,
    usize,
    *const FullscreenDesc,
    usize,
    *mut usize,
) -> i32;
type CreateForComposition =
    unsafe extern "system" fn(usize, usize, usize, usize, *mut usize) -> i32;

/// Armed detour slots for DXGI swap-chain and factory fullscreen hooks.
struct SwapChainHooks {
    set_fullscreen: DetourSlot<SetFullscreen>,
    get_fullscreen: DetourSlot<GetFullscreen>,
    resize_target: DetourSlot<ResizeTarget>,
    make_association: DetourSlot<MakeWindowAssociation>,
    create_swap_chain: DetourSlot<CreateSwapChain>,
    create_for_hwnd: DetourSlot<CreateForHwnd>,
    create_for_composition: DetourSlot<CreateForComposition>,
}

impl SwapChainHooks {
    const fn new() -> Self {
        Self {
            set_fullscreen: DetourSlot::new(),
            get_fullscreen: DetourSlot::new(),
            resize_target: DetourSlot::new(),
            make_association: DetourSlot::new(),
            create_swap_chain: DetourSlot::new(),
            create_for_hwnd: DetourSlot::new(),
            create_for_composition: DetourSlot::new(),
        }
    }
}

static SWAPCHAIN_HOOKS: SwapChainHooks = SwapChainHooks::new();

/// `DXGI_MWA_NO_ALT_ENTER`.
const NO_ALT_ENTER: u32 = 2;

/// `DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH`.
pub(super) const ALLOW_MODE_SWITCH: u32 = 0x2;

/// `DXGI_SWAP_CHAIN_FULLSCREEN_DESC`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FullscreenDesc {
    pub(crate) refresh_num: u32,
    pub(crate) refresh_den: u32,
    pub(crate) scanline: u32,
    pub(crate) scaling: u32,
    pub(crate) windowed: i32,
}

/// Strips `DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH` while the copy is kept windowed so
/// DXGI cannot change the display mode on a swap chain create or resize.
pub(in crate::video) fn keep_flags(flags: u32, windowed: bool) -> u32 {
    if windowed {
        flags & !ALLOW_MODE_SWITCH
    } else {
        flags
    }
}

/// Hooks the fullscreen calls of DXGI's swap chains, factories, and outputs, found through
/// the throwaway swap chain `swap` (dxgi.rs): every swap chain, factory and output shares them.
pub fn install_dxgi(swap: usize) -> usize {
    // SAFETY: `swap` is a live `IDXGISwapChain` pointer created by the caller.
    let unwrapped_swap = unsafe { crate::video::com::unwrap_reshade::<IDXGISwapChain>(swap) };
    let swap_raw = unwrapped_swap.as_ref().map_or(swap, ComPtr::as_raw);
    // SAFETY: `swap_raw` is a live `IDXGISwapChain` pointer.
    let Some(swap_ref) = (unsafe { ComRef::<IDXGISwapChain>::from_raw(swap_raw) }) else {
        return 0;
    };
    let set_fs_addr = swap_ref.set_fullscreen_state_slot();
    let get_fs_addr = swap_ref.get_fullscreen_state_slot();
    let resize_target_addr = swap_ref.resize_target_slot();
    let mut create_swap_addr = None;
    let mut make_assoc_addr = None;
    let mut create_hwnd_addr = None;
    let mut create_comp_addr = None;
    if let Some(factory) = swap_ref.parent::<IDXGIFactory>() {
        // SAFETY: `factory.as_raw()` is a live `IDXGIFactory` pointer.
        let unwrapped_factory =
            unsafe { crate::video::com::unwrap_reshade::<IDXGIFactory>(factory.as_raw()) };
        let target_factory = unwrapped_factory.as_ref().unwrap_or(&factory);
        create_swap_addr = Some(target_factory.create_swap_chain_slot());
        make_assoc_addr = Some(target_factory.make_window_association_slot());
        if let Some(f2) = target_factory.query::<IDXGIFactory2>() {
            // SAFETY: `f2.as_raw()` is a live `IDXGIFactory2` pointer.
            let unwrapped_f2 =
                unsafe { crate::video::com::unwrap_reshade::<IDXGIFactory2>(f2.as_raw()) };
            let target_f2 = unwrapped_f2.as_ref().unwrap_or(&f2);
            create_hwnd_addr = Some(target_f2.create_swap_chain_for_hwnd_slot());
            create_comp_addr = Some(target_f2.create_swap_chain_for_composition_slot());
        }
    }
    drop(unwrapped_swap);
    macro_rules! count_enabled {
        ($($field:ident),* $(,)?) => {
            0usize $(+ usize::from(SWAPCHAIN_HOOKS.$field.get().is_some_and(|h| h.is_enabled())))*
        };
    }
    let enabled_count = || {
        count_enabled!(
            set_fullscreen,
            get_fullscreen,
            resize_target,
            create_swap_chain,
            make_association,
            create_for_hwnd,
            create_for_composition,
        )
    };
    let before = enabled_count();
    crate::sys::detour::batch(|| {
        let _ = arm(
            &SWAPCHAIN_HOOKS.set_fullscreen,
            set_fs_addr,
            set_fullscreen as SetFullscreen,
            "IDXGISwapChain::SetFullscreenState",
        );
        let _ = arm(
            &SWAPCHAIN_HOOKS.get_fullscreen,
            get_fs_addr,
            get_fullscreen as GetFullscreen,
            "IDXGISwapChain::GetFullscreenState",
        );
        let _ = arm(
            &SWAPCHAIN_HOOKS.resize_target,
            resize_target_addr,
            resize_target as ResizeTarget,
            "IDXGISwapChain::ResizeTarget",
        );
        if let Some(a) = create_swap_addr {
            let _ = arm(
                &SWAPCHAIN_HOOKS.create_swap_chain,
                a,
                create_swap_chain as CreateSwapChain,
                "IDXGIFactory::CreateSwapChain",
            );
        }
        if let Some(a) = make_assoc_addr {
            let _ = arm(
                &SWAPCHAIN_HOOKS.make_association,
                a,
                make_window_association as MakeWindowAssociation,
                "IDXGIFactory::MakeWindowAssociation",
            );
        }
        if let Some(a) = create_hwnd_addr {
            let _ = arm(
                &SWAPCHAIN_HOOKS.create_for_hwnd,
                a,
                create_for_hwnd as CreateForHwnd,
                "IDXGIFactory2::CreateSwapChainForHwnd",
            );
        }
        if let Some(a) = create_comp_addr {
            let _ = arm(
                &SWAPCHAIN_HOOKS.create_for_composition,
                a,
                create_for_composition as CreateForComposition,
                "IDXGIFactory2::CreateSwapChainForComposition",
            );
        }
    });
    enabled_count().saturating_sub(before) + install_dxgi_output()
}

/// A swap chain was made: what's known of the one before at its address goes (a
/// fullscreen one's wish too: a windowed one made at the same address isn't it).
pub(super) fn made_swap(swap: usize, device: usize) {
    wanted(swap, false);
    crate::video::dxgi::forget(swap);
    crate::video::d3d12::note_swap(swap, device);
}

/// Records a newly created swap chain, clearing stale state for its address before
/// recording whether the game asked for fullscreen so `made_swap` never wipes `want_fs`.
pub(super) fn finish_create(
    swap: usize,
    device: usize,
    want_fs: bool,
    dims: Option<(u32, u32, usize)>,
) {
    made_swap(swap, device);
    STATE
        .atomics
        .composition_refused
        .store(false, Ordering::Release);
    if want_fs {
        wanted(swap, true);
    }
    if let Some((w, h, hwnd)) = dims {
        if want_fs {
            note_backbuffer_size(swap, w, h);
        } else {
            note_requested(swap, w, h, hwnd, "DXGI");
        }
    }
}

unsafe fn finish_virtual_create(
    out: *mut usize,
    swap: usize,
    device: usize,
    w: u32,
    h: u32,
    hwnd: usize,
    want_fs: bool,
) -> i32 {
    if want_fs {
        told("a fullscreen swap chain");
    }
    // SAFETY: `out` is a non-null caller out-parameter for the created swap chain pointer.
    unsafe { out.write(swap) };
    finish_create(swap, device, want_fs, Some((w, h, hwnd)));
    S_OK
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_fullscreen(swap: usize, fullscreen: i32, target: usize) -> i32 {
        if !keep_windowed() {
            return SWAPCHAIN_HOOKS
                .set_fullscreen
                // SAFETY: `real` is the original `SetFullscreenState` trampoline; forwarding args verbatim.
                .call_or(E_FAIL, |real| unsafe { real.call(swap, fullscreen, target) });
        }
        wanted(swap, fullscreen != 0);
        if fullscreen != 0 {
            told("SetFullscreenState");
        }
        // Shows whether the game re-applies its video mode (after its pane was resized, say).
        crate::log_throttled!(6, |n| {
            log!("video: the game sets its swap chain {} (SetFullscreenState, call {n}): it stays windowed in its pane", if fullscreen != 0 { "fullscreen" } else { "windowed" });
        });
        // Back to windowed if it went fullscreen before the copy was put in a pane.
        let mut now = 0i32;
        let Some(get) = SWAPCHAIN_HOOKS.get_fullscreen.get() else { return S_OK };
        // SAFETY: `get` is the original `GetFullscreenState` trampoline and `&mut now` is valid.
        if unsafe { get.call(swap, &mut now, std::ptr::null_mut()) } >= 0 && now != 0 {
            return SWAPCHAIN_HOOKS
                .set_fullscreen
                // SAFETY: `real` is the original `SetFullscreenState` trampoline; forcing windowed mode.
                .call_or(E_FAIL, |real| unsafe { real.call(swap, 0, 0) });
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_fullscreen(swap: usize, fullscreen: *mut i32, target: *mut usize) -> i32 {
        let hr = SWAPCHAIN_HOOKS
            .get_fullscreen
            // SAFETY: `real` is the original `GetFullscreenState` trampoline; forwarding args verbatim.
            .call_or(E_FAIL, |real| unsafe { real.call(swap, fullscreen, target) });
        if hr < 0 || !keep_windowed() || !STATE.is_wanted(swap) {
            return hr;
        }
        if !fullscreen.is_null() {
            // SAFETY: `fullscreen` was checked non-null above.
            unsafe { fullscreen.write(1) };
        }
        // The output a fullscreen swap chain would be on: the one its window is on.
        if !target.is_null()
            // SAFETY: `target` was checked non-null above.
            && unsafe { target.read() } == 0
            // SAFETY: `swap` is a live `IDXGISwapChain` pointer.
            && let Some(swap_ref) = (unsafe { ComRef::<IDXGISwapChain>::from_raw(swap) })
            && let Some(out) = swap_ref.containing_output()
        {
            // SAFETY: `target` was checked non-null above and receives an owned `IDXGIOutput`.
            unsafe { target.write(out.into_raw()) };
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn resize_target(swap: usize, mode: usize) -> i32 {
        if keep_windowed() {
            if mode != 0 && crate::sys::win::readable(mode, std::mem::size_of::<ModeDesc>()) {
                // SAFETY: `mode` is non-zero and verified readable for `size_of::<ModeDesc>()`.
                let m = unsafe { (mode as *const ModeDesc).read_unaligned() };
                crate::log_throttled!(4, |n| {
                    log!("video: the game asks for its window or display mode at {}x{} (ResizeTarget, call {n}): left as it is, the pane sizes the window", m.width, m.height);
                });
            }
            return S_OK;
        }
        SWAPCHAIN_HOOKS
            .resize_target
            // SAFETY: `real` is the original `ResizeTarget` trampoline; forwarding args verbatim.
            .call_or(E_FAIL, |real| unsafe { real.call(swap, mode) })
    }
}

crate::sys::ffi::ffi_fn! {
    /// DXGI watches the game's window for Alt+Enter and switches the swap chain to
    /// fullscreen itself: in a pane that's turned off, as the game's own switch is.
    unsafe extern "system" fn make_window_association(factory: usize, hwnd: usize, flags: u32) -> i32 {
        if !keep_windowed() || hwnd == 0 || flags & NO_ALT_ENTER != 0 {
            return SWAPCHAIN_HOOKS
                .make_association
                // SAFETY: `real` is the original `MakeWindowAssociation` trampoline; forwarding args verbatim.
                .call_or(E_FAIL, |real| unsafe { real.call(factory, hwnd, flags) });
        }
        told_alt_enter(hwnd);
        SWAPCHAIN_HOOKS
            .make_association
            // SAFETY: `real` is the original `MakeWindowAssociation` trampoline; adding `DXGI_MWA_NO_ALT_ENTER`.
            .call_or(E_FAIL, |real| unsafe { real.call(factory, hwnd, flags | NO_ALT_ENTER) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_swap_chain(factory: usize, device: usize, desc: *mut SwapChainDesc, out: *mut usize) -> i32 {
        let desc_readable = !desc.is_null()
            && crate::sys::win::readable(desc as usize, std::mem::size_of::<SwapChainDesc>());
        let desc_writable = desc_readable
            && crate::sys::win::writable(desc as usize, std::mem::size_of::<SwapChainDesc>());
        if desc_readable
            && !out.is_null()
            && crate::video::virtual_swapchain::should_try()
            // SAFETY: `desc_readable` verified readability of `SwapChainDesc`.
            && !crate::video::lower_layer_presents(|| unsafe { (&raw const (*desc).window).read_unaligned() })
        {
            let keep_win = keep_windowed();
            // SAFETY: `desc_readable` verified readability of `SwapChainDesc`.
            let desc_val = unsafe { desc.read_unaligned() };
            let want_fs = keep_win && desc_val.windowed == 0;
            // SAFETY: `factory`, `device`, and `&desc_val` are valid arguments to `try_create_swap_chain`.
            if let Some((swap, w, h)) = unsafe { crate::video::virtual_swapchain::try_create_swap_chain(factory, device, &desc_val, keep_win) } {
                // SAFETY: `out` was checked non-null above.
                return unsafe { finish_virtual_create(out, swap, device, w, h, desc_val.window, want_fs) };
            }
        }
        if !keep_windowed() || !desc_readable {
            let hr = SWAPCHAIN_HOOKS
                .create_swap_chain
                // SAFETY: `real` is the original `CreateSwapChain` trampoline; forwarding args verbatim.
                .call_or(E_FAIL, |real| unsafe { real.call(factory, device, desc, out) });
            if hr >= 0 && !out.is_null() {
                let dims = desc_readable
                    .then(|| {
                        // SAFETY: `desc_readable` verified readability of `SwapChainDesc`.
                        let d = unsafe { desc.read_unaligned() };
                        (d.windowed != 0).then_some((d.width, d.height, d.window))
                    })
                    .flatten();
                // SAFETY: `out` is non-null and populated by a successful `CreateSwapChain` call.
                finish_create(unsafe { out.read_unaligned() }, device, false, dims);
            }
            return hr;
        }
        // SAFETY: `desc_readable` verified readability of `SwapChainDesc`.
        let orig_desc = unsafe { desc.read_unaligned() };
        // SAFETY: `desc_readable` verified `desc` is non-null and points to `SwapChainDesc`.
        let windowed_ptr = unsafe { &raw mut (*desc).windowed };
        // SAFETY: `desc_readable` verified `desc` is non-null and points to `SwapChainDesc`.
        let flags_ptr = unsafe { &raw mut (*desc).flags };
        let orig_windowed = orig_desc.windowed;
        let orig_flags = orig_desc.flags;
        let (req_w, req_h, req_hwnd) = (orig_desc.width, orig_desc.height, orig_desc.window);
        let want_fs = orig_windowed == 0;
        crate::log_throttled!(3, |n| {
            log!("video: the game creates a DXGI swap chain {req_w}x{req_h} (windowed={orig_windowed}, hwnd=0x{req_hwnd:x}, call {n})");
        });
        let new_flags = keep_flags(orig_flags, true);
        if want_fs && desc_writable {
            told("a fullscreen swap chain");
            // The game's own description, windowed for the call and put back after.
            // SAFETY: `desc_writable` verified writability of `SwapChainDesc`.
            unsafe { windowed_ptr.write_unaligned(1) };
        }
        if new_flags != orig_flags && desc_writable {
            // SAFETY: `desc_writable` verified writability of `SwapChainDesc`.
            unsafe { flags_ptr.write_unaligned(new_flags) };
        }
        let hr = SWAPCHAIN_HOOKS
            .create_swap_chain
            // SAFETY: `real` is the original `CreateSwapChain` trampoline; forwarding args verbatim.
            .call_or(E_FAIL, |real| unsafe { real.call(factory, device, desc, out) });
        if want_fs && desc_writable {
            // SAFETY: `desc_writable` verified writability of `SwapChainDesc`.
            unsafe { windowed_ptr.write_unaligned(orig_windowed) };
        }
        if new_flags != orig_flags && desc_writable {
            // SAFETY: `desc_writable` verified writability of `SwapChainDesc`.
            unsafe { flags_ptr.write_unaligned(orig_flags) };
        }
        if hr >= 0 && !out.is_null() {
            // SAFETY: `out` is non-null and populated by a successful `CreateSwapChain` call.
            finish_create(unsafe { out.read_unaligned() }, device, want_fs, Some((req_w, req_h, req_hwnd)));
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_for_hwnd(
        factory: usize,
        device: usize,
        hwnd: usize,
        desc: usize,
        fs: *const FullscreenDesc,
        output: usize,
        out: *mut usize,
    ) -> i32 {
        let fs_val = (!fs.is_null()
            && crate::sys::win::readable(fs as usize, std::mem::size_of::<FullscreenDesc>()))
            // SAFETY: `fs` is non-null and verified readable for `FullscreenDesc`.
            .then(|| unsafe { fs.read_unaligned() });
        let desc1_readable = desc != 0
            && crate::sys::win::readable(desc, std::mem::size_of::<crate::video::virtual_swapchain::SwapChainDesc1>());
        if desc1_readable
            && !out.is_null()
            && output == 0
            && crate::video::virtual_swapchain::should_try()
            && !crate::video::lower_layer_presents(|| hwnd)
        {
            let keep_win = keep_windowed();
            let want_fs = keep_win && fs_val.is_some_and(|f| f.windowed == 0);
            // SAFETY: `desc1_readable` verified readability of `SwapChainDesc1`.
            let desc_val = unsafe { (desc as *const crate::video::virtual_swapchain::SwapChainDesc1).read_unaligned() };
            // SAFETY: `factory`, `device`, `hwnd`, and `&desc_val` are valid caller arguments.
            if let Some((swap, w, h)) = unsafe { crate::video::virtual_swapchain::try_create_for_hwnd(factory, device, hwnd, &desc_val, fs_val, keep_win) } {
                // SAFETY: `out` was checked non-null above.
                return unsafe { finish_virtual_create(out, swap, device, w, h, hwnd, want_fs) };
            }
        }
        if !keep_windowed() {
            let hr = SWAPCHAIN_HOOKS
                .create_for_hwnd
                // SAFETY: `real` is the original `CreateSwapChainForHwnd` trampoline; forwarding args verbatim.
                .call_or(E_FAIL, |real| unsafe { real.call(factory, device, hwnd, desc, fs, output, out) });
            if hr >= 0 && !out.is_null() {
                let dims = (desc != 0
                    && fs_val.is_none_or(|f| f.windowed != 0)
                    && crate::sys::win::readable(desc, std::mem::size_of::<[u32; 2]>()))
                .then(|| {
                    // SAFETY: `desc` is non-zero and verified readable for `[Width, Height]`.
                    let d = unsafe { (desc as *const [u32; 2]).read_unaligned() };
                    (d[0], d[1], hwnd)
                });
                // SAFETY: `out` is non-null and populated by a successful `CreateSwapChainForHwnd` call.
                finish_create(unsafe { out.read_unaligned() }, device, false, dims);
            }
            return hr;
        }
        // Copy DXGI_SWAP_CHAIN_DESC1 (12 u32s, Flags at index 11) so we can strip mode switch
        // without mutating the caller's const struct.
        let desc1 = (desc != 0 && crate::sys::win::readable(desc, std::mem::size_of::<[u32; 12]>())).then(|| {
            // SAFETY: `desc` is non-zero and verified readable for `DXGI_SWAP_CHAIN_DESC1` (12 u32s).
            let mut d = unsafe { (desc as *const [u32; 12]).read_unaligned() };
            d[11] = keep_flags(d[11], true);
            d
        });
        let desc_arg = desc1.as_ref().map_or(desc, |d| d.as_ptr() as usize);
        let want_fs = fs_val.is_some_and(|f| f.windowed == 0);
        if let Some(d) = desc1 {
            let (req_w, req_h) = (d[0], d[1]);
            crate::log_throttled!(3, |n| {
                log!("video: the game creates a DXGI swap chain for hwnd 0x{hwnd:x} at {req_w}x{req_h} (fullscreen={want_fs}, call {n})");
            });
        }
        let windowed = if let Some(mut w) = fs_val.filter(|f| f.windowed == 0) {
            told("a fullscreen swap chain");
            w.windowed = 1;
            w
        } else {
            FullscreenDesc { refresh_num: 0, refresh_den: 0, scanline: 0, scaling: 0, windowed: 1 }
        };
        let fs_arg = if want_fs { &raw const windowed } else { fs };
        let hr = SWAPCHAIN_HOOKS
            .create_for_hwnd
            // SAFETY: `real` is the original `CreateSwapChainForHwnd` trampoline; forwarding args verbatim.
            .call_or(E_FAIL, |real| unsafe { real.call(factory, device, hwnd, desc_arg, fs_arg, output, out) });
        if hr >= 0 && !out.is_null() {
            // SAFETY: `out` is non-null and populated by a successful `CreateSwapChainForHwnd` call.
            finish_create(unsafe { out.read_unaligned() }, device, want_fs, desc1.map(|d| (d[0], d[1], hwnd)));
        }
        hr
    }
}

/// Pure helper: whether `IDXGIFactory2::CreateSwapChainForComposition` should return
/// `DXGI_ERROR_UNSUPPORTED` so engines with an HWND fallback route through
/// `CreateSwapChainForHwnd` and get PeerParty's virtual swapchain, fullscreen, and
/// capture hooks.
///
/// `refused` says one was refused already and the game made no other swap chain since: it has
/// no such fallback and would draw nothing, so it gets its composition swap chain, whose
/// presents are captured like any other's.
pub(super) fn reject_composition_swapchain(in_pane: bool, refused: bool) -> Option<i32> {
    (in_pane && !refused).then_some(DXGI_ERROR_UNSUPPORTED)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_for_composition(
        factory: usize,
        device: usize,
        desc: usize,
        output: usize,
        out: *mut usize,
    ) -> i32 {
        let in_pane = crate::window::in_pane();
        let already_refused =
            in_pane && STATE.atomics.composition_refused.swap(true, Ordering::AcqRel);
        if let Some(hr) = reject_composition_swapchain(in_pane, already_refused) {
            if !out.is_null() {
                // SAFETY: `out` was checked non-null above.
                unsafe { out.write(0) };
            }
            told_composition();
            return hr;
        }
        let hr = SWAPCHAIN_HOOKS
            .create_for_composition
            // SAFETY: `real` is the original `CreateSwapChainForComposition` trampoline; forwarding args verbatim.
            .call_or(E_FAIL, |real| unsafe { real.call(factory, device, desc, output, out) });
        if hr >= 0 && !out.is_null() {
            // SAFETY: `out` is non-null and holds the swap chain the successful call returned.
            made_swap(unsafe { out.read() }, device);
            if in_pane {
                crate::log_throttled!(1, |_| {
                    log!("video: the game has no fallback for its composition swap chain: it gets one, and its frames are copied from it");
                });
            }
        }
        hr
    }
}
