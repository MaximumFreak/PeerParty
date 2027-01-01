//! Native Wayland compositor window backend (`VK_KHR_wayland_surface`):
//!
//! Used automatically on Wayland desktops (SteamOS 3.8+ KDE Plasma 6 Wayland, GNOME,
//! Sway, Hyprland) whenever `WAYLAND_DISPLAY` is set and PeerParty is not inside
//! Gamescope's single-output XWayland session (override with `PEERPARTY_BACKEND=x11`).
//!
//! Advantages over XWayland (`x11.rs`):
//! - Per-monitor fullscreen placement via `xdg_toplevel::set_fullscreen(Some(wl_output))`
//!   matched directly by connector name (`HDMI-A-1`, `eDP-1`, `DP-1`).
//! - Exact live per-surface fractional scaling via `wp_fractional_scale_v1` (1/120ths).
//! - 1:1 native physical-pixel Vulkan swapchains via `wp_viewporter`, eliminating
//!   compositor bitmap blur on fractionally scaled 4K/HiDPI displays.
//! - Native Wayland keyboard (`wl_keyboard` evdev scancodes), pointer (`wl_pointer`),
//!   unaccelerated relative mouse deltas (`zwp_relative_pointer_v1`), and pointer warp
//!   (`wp_pointer_warp_v1`).
//!
//! Pure coordinate/scale/output-selection helpers compile and run unit tests on both
//! Windows and Linux; the Wayland event loop and Vulkan surface creation are Unix-only.

#![cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix or in unit tests")
)]

use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2};

use peerparty_rt::display::MonitorBounds;

#[cfg(unix)]
mod dispatch;
#[cfg(unix)]
mod imp;
#[cfg(test)]
mod tests;

#[cfg(unix)]
pub(crate) use imp::run;

/// Linux `input-event-codes.h` primary (left) mouse button code.
pub const BTN_LEFT: u32 = 0x110;
/// Linux `input-event-codes.h` secondary (right) mouse button code.
pub const BTN_RIGHT: u32 = 0x111;
/// Linux `input-event-codes.h` middle mouse button code.
pub const BTN_MIDDLE: u32 = 0x112;
/// Linux `input-event-codes.h` side (X1) mouse button code.
pub const BTN_SIDE: u32 = 0x113;
/// Linux `input-event-codes.h` extra (X2) mouse button code.
pub const BTN_EXTRA: u32 = 0x114;

/// Computes the native physical Vulkan swapchain extent for a Wayland surface of logical
/// size `(logical_w, logical_h)` under `wp_fractional_scale_v1` scale `scale_120 / 120.0`,
/// using the protocol's halfway-away-from-zero rounding rule.
pub fn physical_extent_for_fractional_scale(
    logical_w: u32,
    logical_h: u32,
    scale_120: u32,
) -> (u32, u32) {
    let s = u64::from(scale_120.clamp(60, 480));
    let pw = ((u64::from(logical_w.max(1)) * s + 60) / 120).max(1) as u32;
    let ph = ((u64::from(logical_h.max(1)) * s + 60) / 120).max(1) as u32;
    (pw, ph)
}

/// Computes the physical Vulkan swapchain extent for a fullscreen Wayland surface pinned to
/// an output whose native rotated physical mode is `output_phys` and logical size is
/// `output_log`. Snaps to `output_phys` whenever `xdg_toplevel.configure` matches
/// `output_log` or fractional rounding lands within ±2 px of `output_phys`, eliminating
/// off-by-1 heights (such as `1280x801` on a `1280x800` panel at 110%/135%/150% scale)
/// and preserving direct scanout. Returns `(extent, snapped)`.
pub fn fullscreen_physical_extent(
    logical_w: u32,
    logical_h: u32,
    scale_120: u32,
    output_phys: Option<(u32, u32)>,
    output_log: Option<(u32, u32)>,
) -> ((u32, u32), bool) {
    let raw = physical_extent_for_fractional_scale(logical_w, logical_h, scale_120);
    if let Some((ow, oh)) = output_phys
        && ow > 0
        && oh > 0
    {
        let exact_logical = output_log.is_some_and(|(lw, lh)| lw == logical_w && lh == logical_h);
        let near_phys = raw.0.abs_diff(ow) <= 2 && raw.1.abs_diff(oh) <= 2;
        if exact_logical || near_phys {
            return ((ow, oh), raw != (ow, oh));
        }
    }
    (raw, false)
}

/// On low-power handhelds (e.g. SteamOS) with `wp_viewporter` available, caps oversized
/// external-display Vulkan swapchains (such as 4K `3840x2160` TVs) to fit within
/// `1920x1080` (aspect-preserving, even pixels). KWin's hardware DRM plane scaler upscales
/// 1080p -> 4K at 0% GPU shader cost, slashing compositor swapchain VRAM and CAS fragment
/// shading by 4x without triggering TV mode switches. Returns `(swap_extent, capped)`.
pub fn handheld_swapchain_extent(
    phys: (u32, u32),
    has_viewport: bool,
    low_power: bool,
) -> ((u32, u32), bool) {
    if !low_power || !has_viewport || phys.0 == 0 || phys.1 == 0 {
        return (phys, false);
    }
    const MAX_W: u32 = 1920;
    const MAX_H: u32 = 1080;
    if u64::from(phys.0) * u64::from(phys.1) <= u64::from(MAX_W) * u64::from(MAX_H) {
        return (phys, false);
    }
    let scale = (f64::from(MAX_W) / f64::from(phys.0))
        .min(f64::from(MAX_H) / f64::from(phys.1))
        .min(1.0);
    let w = (((f64::from(phys.0) * scale).round() as u32) & !1)
        .max(2)
        .min(phys.0);
    let h = (((f64::from(phys.1) * scale).round() as u32) & !1)
        .max(2)
        .min(phys.1);
    ((w, h), (w, h) != phys)
}

/// Effective scale numerator (in 120ths) mapping Wayland surface-local logical coordinates
/// into actual swapchain pixels. Matches `fallback_scale_120` normally, and automatically
/// reflects a `wp_viewporter`-capped 1080p swapchain on a 4K output (`1.0x` = 120/120).
pub fn swapchain_scale_120(
    swap_size: (u32, u32),
    logical_size: (u32, u32),
    fallback_scale_120: u32,
) -> u32 {
    if swap_size.0 == 0 || logical_size.0 == 0 {
        return fallback_scale_120.clamp(60, 480);
    }
    ((f64::from(swap_size.0) / f64::from(logical_size.0)) * 120.0)
        .round()
        .clamp(60.0, 480.0) as u32
}

/// Present-mode bucket for detecting when a `sync_interval` change requires recreating the
/// Wayland Vulkan swapchain (`0` = unsynced `IMMEDIATE`/`MAILBOX`, `>=1` = synced `MAILBOX`).
fn wayland_sync_bucket(sync_interval: u8) -> u8 {
    u8::from(sync_interval != 0)
}

/// Pure update helper for the per-monitor Wayland keyboard focus bitmask.
pub fn wayland_focus_mask_update(mask: u64, monitor: usize, entered: bool) -> u64 {
    let bit = 1u64 << monitor.min(63);
    if entered { mask | bit } else { mask & !bit }
}

/// Pure decision predicate for whether PeerParty remains logically foreground when all
/// native Wayland surfaces report `wl_keyboard::Leave` (`focus_mask == 0`).
pub fn wayland_effective_focus(
    focus_mask: u64,
    xwayland_session_focused: bool,
    couch_fullscreen: bool,
) -> bool {
    focus_mask != 0 || xwayland_session_focused || couch_fullscreen
}

/// Converts Wayland surface-local logical pointer coordinates to physical swapchain pixels.
pub fn logical_to_physical_pos(surface_x: f64, surface_y: f64, scale_120: u32) -> (i32, i32) {
    let scale = f64::from(scale_120.clamp(60, 480)) / 120.0;
    (
        (surface_x * scale).round() as i32,
        (surface_y * scale).round() as i32,
    )
}

/// Converts physical swapchain client coordinates back to Wayland surface-local logical
/// coordinates (for `wp_pointer_warp_v1`).
pub fn physical_to_logical_pos(px: i32, py: i32, scale_120: u32) -> (f64, f64) {
    let scale = f64::from(scale_120.clamp(60, 480)) / 120.0;
    (f64::from(px) / scale, f64::from(py) / scale)
}

/// Maps a Linux `wl_pointer.button` code to `(input_shm_mouse_bit, shell_ui_left_or_right)`.
pub fn wayland_button_to_mouse(btn: u32) -> Option<(u32, Option<bool>)> {
    match btn {
        BTN_LEFT => Some((MOUSE_LEFT, Some(true))),
        BTN_RIGHT => Some((MOUSE_RIGHT, Some(false))),
        BTN_MIDDLE => Some((MOUSE_MIDDLE, None)),
        BTN_SIDE => Some((MOUSE_X1, None)),
        BTN_EXTRA => Some((MOUSE_X2, None)),
        _ => None,
    }
}

/// Converts a Wayland `wl_pointer.axis` vertical scroll value (`+` = scroll down, ~10..15
/// logical units per wheel detent) to `(egui_wheel_steps, win32_wheel_delta)` where
/// positive is scroll up.
pub fn wayland_axis_to_wheel(value: f64) -> (f32, i32) {
    if !value.is_finite() || value.abs() < 1e-4 {
        return (0.0, 0);
    }
    let steps = (-value / 15.0).clamp(-10.0, 10.0) as f32;
    let delta = (steps * 120.0).round().clamp(-32_768.0, 32_767.0) as i32;
    let delta = if delta == 0 {
        if value < 0.0 { 120 } else { -120 }
    } else {
        delta
    };
    (steps, delta)
}

/// Matches a compositor output list `(connector_name, log_x, log_y, phys_w, phys_h)` to
/// the target monitor by connector name -> logical origin -> physical dimensions -> index.
/// Skips phantom `Unknown-*` / `None-*` outputs during fallback matching whenever at least
/// one real output exists.
pub fn select_target_output_index(
    outputs: &[(String, i32, i32, u32, u32)],
    target_name: Option<&str>,
    target_bounds: MonitorBounds,
    fallback_idx: usize,
) -> Option<usize> {
    if outputs.is_empty() {
        return None;
    }
    if let Some(name) = target_name.filter(|s| !s.is_empty())
        && let Some(idx) = outputs
            .iter()
            .position(|(n, _, _, _, _)| n.eq_ignore_ascii_case(name))
    {
        return Some(idx);
    }
    let has_real = outputs
        .iter()
        .any(|(n, _, _, _, _)| !peerparty_rt::linux_display::is_phantom_output(n));
    let eligible = |n: &str| !has_real || !peerparty_rt::linux_display::is_phantom_output(n);
    if let Some(idx) = outputs
        .iter()
        .position(|(n, x, y, _, _)| eligible(n) && *x == target_bounds.x && *y == target_bounds.y)
    {
        return Some(idx);
    }
    if let Some(idx) = outputs.iter().position(|(n, _, _, w, h)| {
        eligible(n) && *w == target_bounds.width && *h == target_bounds.height
    }) {
        return Some(idx);
    }
    let mut last = None;
    let mut seen = 0usize;
    for (i, (n, _, _, _, _)) in outputs.iter().enumerate() {
        if eligible(n) {
            if seen == fallback_idx {
                return Some(i);
            }
            seen += 1;
            last = Some(i);
        }
    }
    last
}
