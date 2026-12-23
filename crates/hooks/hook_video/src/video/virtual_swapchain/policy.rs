//! Policy, eligibility, and slot-selection helpers for zero-copy virtual DXGI swapchains.

use std::sync::atomic::{AtomicBool, Ordering};

use peerparty_protocol::env;
use peerparty_protocol::frame_ring::SLOTS;

use super::{
    D3D11_MAX_MULTISAMPLE_SAMPLE_COUNT, DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_SWAP_EFFECT_SEQUENTIAL, MAX_DIMENSION, MIN_DIMENSION,
    SwapChainDesc1, capture,
};
use crate::log;

/// Pure env-var parser: enabled by default unless explicitly set to `0`/`false`/`off`/`no`.
pub(crate) fn is_virtual_swapchain_enabled_val(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
    }
}

/// Pure policy helper: returns `true` when virtual DXGI swapchain should be enabled
/// given `PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN` and whether a conflicting graphics hook
/// (OBS Game Capture or ReShade) is loaded.
/// Explicit `0`/`false`/`off`/`no` always disables; explicit `1`/`true`/`on`/`yes`
/// forces it on even when a conflicting hook is loaded; unset/default auto-disables when
/// one is loaded.
pub(crate) fn virtual_swapchain_allowed_val(val: Option<&str>, conflict_hook_loaded: bool) -> bool {
    if !is_virtual_swapchain_enabled_val(val) {
        return false;
    }
    !conflict_hook_loaded || val.and_then(env::parse_bool) == Some(true)
}

static OBS_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);
static RESHADE_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// Returns `true` unless `PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN` is explicitly disabled or
/// OBS Game Capture / ReShade is loaded (unless explicitly forced on).
pub(crate) fn is_virtual_swapchain_enabled() -> bool {
    let val = std::env::var(env::DXGI_VIRTUAL_SWAPCHAIN).ok();
    if !is_virtual_swapchain_enabled_val(val.as_deref()) {
        return false;
    }
    let obs = crate::video::obs_graphics_hook_loaded();
    let reshade = crate::video::reshade_loaded();
    if !virtual_swapchain_allowed_val(val.as_deref(), obs || reshade) {
        if obs && !OBS_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
            log!(
                "video: OBS graphics hook detected; disabling virtual DXGI swapchain for coexistence (set {}=1 to force)",
                env::DXGI_VIRTUAL_SWAPCHAIN
            );
        }
        if reshade && !RESHADE_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
            log!(
                "video: ReShade detected; disabling virtual DXGI swapchain for coexistence (set {}=1 to force)",
                env::DXGI_VIRTUAL_SWAPCHAIN
            );
        }
        return false;
    }
    true
}

/// Fast gate before checking device/descriptor eligibility.
pub(in crate::video) fn should_try() -> bool {
    !crate::sys::wine::is_wine()
        && capture::wanted()
        && !capture::pixels()
        && is_virtual_swapchain_enabled()
}

/// Returns `true` when `format` is a standard swapchain format supported directly by the
/// Windows compositor (`gfx::gpu`).
pub(crate) fn is_supported_format(format: u32) -> bool {
    matches!(format, 10 | 24 | 28 | 29 | 87 | 91)
}

/// Returns `true` when `format` is supported for a D3D11 virtual swapchain (including
/// typed `_SRGB` formats `29` / `91`, which the compositor opens with an `_SRGB` SRV).
pub(crate) fn is_supported_d3d11_format(format: u32) -> bool {
    is_supported_format(format)
}

/// Returns `true` for legacy BitBlt swap effects (`DISCARD` / `SEQUENTIAL`).
pub(crate) fn is_bitblt_swap_effect(swap_effect: u32) -> bool {
    matches!(
        swap_effect,
        DXGI_SWAP_EFFECT_DISCARD | DXGI_SWAP_EFFECT_SEQUENTIAL
    )
}

/// Returns `true` for flip-model swap effects (`FLIP_SEQUENTIAL` / `FLIP_DISCARD`).
pub(crate) fn is_flip_swap_effect(swap_effect: u32) -> bool {
    matches!(
        swap_effect,
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL | DXGI_SWAP_EFFECT_FLIP_DISCARD
    )
}

/// Returns `true` when `desc` describes a swapchain eligible for zero-copy virtual
/// backing on D3D12 (`is_d3d12 = true`, strictly requiring flip-model with `>= 2`
/// buffers and `sample_count == 1`) or D3D11 (`is_d3d12 = false`, also allowing BitBlt
/// `DISCARD`/`SEQUENTIAL` with `buffer_count >= 1`, `_SRGB` formats, and MSAA).
pub(crate) fn is_eligible_desc_for(
    desc: &SwapChainDesc1,
    hwnd: usize,
    resolved_w: u32,
    resolved_h: u32,
    is_d3d12: bool,
) -> bool {
    if hwnd == 0 || desc.stereo != 0 || desc.sample_count == 0 {
        return false;
    }
    if !(MIN_DIMENSION..=MAX_DIMENSION).contains(&resolved_w)
        || !(MIN_DIMENSION..=MAX_DIMENSION).contains(&resolved_h)
    {
        return false;
    }
    if is_d3d12 {
        if desc.sample_count != 1
            || !is_flip_swap_effect(desc.swap_effect)
            || !(2..=SLOTS as u32).contains(&desc.buffer_count)
        {
            return false;
        }
        is_supported_format(desc.format)
    } else {
        let min_buffers = if is_flip_swap_effect(desc.swap_effect) {
            if desc.sample_count != 1 {
                return false;
            }
            2
        } else if is_bitblt_swap_effect(desc.swap_effect) {
            if desc.sample_count > D3D11_MAX_MULTISAMPLE_SAMPLE_COUNT {
                return false;
            }
            1
        } else {
            return false;
        };
        if !(min_buffers..=SLOTS as u32).contains(&desc.buffer_count) {
            return false;
        }
        is_supported_d3d11_format(desc.format)
    }
}

/// Returns `true` when `desc` describes a flip-model D3D12 swapchain eligible for
/// zero-copy virtual backing.
pub(crate) fn is_eligible_desc(
    desc: &SwapChainDesc1,
    hwnd: usize,
    resolved_w: u32,
    resolved_h: u32,
) -> bool {
    is_eligible_desc_for(desc, hwnd, resolved_w, resolved_h, true)
}

/// Returns `true` when `desc` describes a D3D11 swapchain (flip-model or BitBlt)
/// eligible for virtual backing.
pub(crate) fn is_eligible_d3d11_desc(
    desc: &SwapChainDesc1,
    hwnd: usize,
    resolved_w: u32,
    resolved_h: u32,
) -> bool {
    is_eligible_desc_for(desc, hwnd, resolved_w, resolved_h, false)
}

/// Returns `true` when D3D11 `Present` must copy out of `last_returned_slot` into an
/// alternate ring slot instead of publishing `current_slot` directly: either the game
/// cached its RTV without calling `GetBuffer(0)` since the previous `Present` (including
/// later frames after `cached_rtv` has latched, even if an overlay calls `GetBuffer(0)`),
/// or the swapchain uses `DXGI_SWAP_EFFECT_SEQUENTIAL` (whose buffer 0 contents must stay
/// intact for the game across `Present`).
pub(crate) fn d3d11_needs_copy_out(
    swap_effect: u32,
    get_buffer_called_since_present: bool,
    cached_rtv: bool,
) -> bool {
    cached_rtv || !get_buffer_called_since_present || swap_effect == DXGI_SWAP_EFFECT_SEQUENTIAL
}

/// Resolves which D3D11 ring slot `GetBuffer(0)` should return.
/// Once a swapchain has entered cached-RTV mode (presented at least once without
/// re-querying `GetBuffer(0)`), `GetBuffer(0)` stays pinned to `last_returned_slot` so
/// secondary callers (such as late-loading overlays) receive the game's actual rendered
/// backbuffer instead of an unrendered rotating slot.
pub(crate) fn d3d11_get_buffer_slot(
    cur_slot: usize,
    last_returned_slot: usize,
    cached_rtv: bool,
) -> usize {
    if cached_rtv {
        last_returned_slot
    } else {
        cur_slot
    }
}

/// Number of ring slots available for zero-copy rotation on a D3D11 swapchain.
/// BitBlt `DISCARD` has no rotating `GetCurrentBackBufferIndex` contract (buffer 0 is
/// always the sole backbuffer), so it rotates across all `SLOTS` shared textures even
/// when `buffer_count == 1`. Flip-model swapchains rotate within `0..buffer_count`.
pub(crate) fn d3d11_zero_copy_pool(swap_effect: u32, buffer_count: u32) -> usize {
    if swap_effect == DXGI_SWAP_EFFECT_DISCARD {
        SLOTS
    } else {
        (buffer_count as usize).clamp(1, SLOTS)
    }
}

/// Picks the next backbuffer index in `0..buffer_count` after publishing `current`,
/// optionally excluding a slot (e.g. a D3D11 game's cached `GetBuffer(0)` slot).
/// Returns `None` only when the compositor is live and every candidate slot is busy.
pub(crate) fn pick_next_slot_excluding(
    current: usize,
    buffer_count: usize,
    exclude: Option<usize>,
    compositor_live: bool,
    is_busy: impl Fn(usize) -> bool,
) -> Option<usize> {
    if buffer_count <= 1 {
        return Some(0);
    }
    let mut candidates = (1..buffer_count)
        .map(|off| (current + off) % buffer_count)
        .filter(|&slot| exclude != Some(slot));
    if !compositor_live {
        return candidates.next().or(Some((current + 1) % buffer_count));
    }
    candidates.find(|&slot| !is_busy(slot))
}

/// Picks a copy target slot in `0..SLOTS` distinct from `exclude` for a D3D11 cached-RTV
/// frame, preferring `preferred` when valid and idle, otherwise another idle slot.
pub(crate) fn pick_cached_copy_slot(
    preferred: usize,
    exclude: usize,
    compositor_live: bool,
    is_busy: impl Fn(usize) -> bool,
) -> usize {
    if preferred < SLOTS && preferred != exclude && (!compositor_live || !is_busy(preferred)) {
        return preferred;
    }
    pick_next_slot_excluding(exclude, SLOTS, Some(exclude), compositor_live, is_busy)
        .unwrap_or_else(|| {
            if preferred < SLOTS && preferred != exclude {
                preferred
            } else {
                (exclude + 1) % SLOTS
            }
        })
}

/// Picks the next backbuffer index in `0..buffer_count` after publishing `current`.
/// Returns `None` only when the compositor is live and every other slot is currently busy.
#[cfg(test)]
pub(crate) fn pick_next_slot(
    current: usize,
    buffer_count: usize,
    compositor_live: bool,
    is_busy: impl Fn(usize) -> bool,
) -> Option<usize> {
    pick_next_slot_excluding(current, buffer_count, None, compositor_live, is_busy)
}

#[cfg(test)]
mod obs_tests {
    use super::virtual_swapchain_allowed_val;

    #[test]
    fn obs_coexistence_disables_default_but_respects_explicit_override() {
        assert!(virtual_swapchain_allowed_val(None, false));
        assert!(!virtual_swapchain_allowed_val(None, true));
        assert!(!virtual_swapchain_allowed_val(Some(""), true));
        assert!(!virtual_swapchain_allowed_val(Some("  "), true));
        assert!(virtual_swapchain_allowed_val(Some("1"), true));
        assert!(virtual_swapchain_allowed_val(Some("true"), true));
        assert!(virtual_swapchain_allowed_val(Some("ON"), true));
        assert!(!virtual_swapchain_allowed_val(Some("0"), false));
        assert!(!virtual_swapchain_allowed_val(Some("0"), true));
        assert!(!virtual_swapchain_allowed_val(Some("false"), true));
    }
}
