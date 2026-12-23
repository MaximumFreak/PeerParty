use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::video::com;

use super::fit::{RESIZE_SETTLE, STRETCH_SETTLE};
use super::output::{OUTPUT_HOOKS, OutputDesc, closest_in_pane, install_dxgi_output};
use super::state::STATE;
use super::swapchain::{ALLOW_MODE_SWITCH, finish_create, made_swap};
use super::*;

/// Serializes unit tests that mutate process-global `STATE`.
static TEST_STATE_LOCK: Mutex<()> = Mutex::new(());

/// RAII guard that serializes tests mutating process-global fullscreen `STATE`
/// and resets `STATE` on entry and on drop (including across panics).
#[must_use = "dropping the guard releases fullscreen test serialization and resets STATE"]
struct FullscreenTestGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl FullscreenTestGuard {
    fn new() -> Self {
        let guard = TEST_STATE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        STATE.reset();
        Self { _guard: guard }
    }
}

impl Drop for FullscreenTestGuard {
    fn drop(&mut self) {
        STATE.reset();
    }
}

fn mode(w: u32, h: u32, num: u32, den: u32) -> ModeDesc {
    ModeDesc {
        width: w,
        height: h,
        refresh_num: num,
        refresh_den: den,
        format: 28,
        scanline: 1,
        scaling: 0,
    }
}

#[test]
fn create_for_hwnd_keeps_fullscreen_wish_after_made_swap() {
    let _guard = FullscreenTestGuard::new();
    let swap = 0x5555_1230usize;
    // Creating a fullscreen swap chain must record it as wanted after clearing stale
    // state for that address (not wipe the wish immediately after setting it).
    finish_create(swap, 0, true, None);
    assert!(STATE.is_wanted(swap), "fullscreen wish stays recorded");
    // A later windowed swap chain at the same address clears the old wish.
    finish_create(swap, 0, false, None);
    assert!(
        !STATE.is_wanted(swap),
        "windowed swap chain clears stale wish"
    );
    // Explicit cleanup on window destroy also removes the entry.
    finish_create(swap, 0, true, None);
    forget_swap(swap);
    assert!(!STATE.is_wanted(swap));
}

#[test]
fn state_reset_clears_consolidated_fullscreen_state() {
    let _guard = FullscreenTestGuard::new();
    let swap = 0x5555_4560usize;
    finish_create(swap, 0, true, None);
    assert!(STATE.is_wanted(swap));
    assert!(exclusive_wanted());

    STATE.reset();
    assert!(!STATE.is_wanted(swap));
    assert!(!exclusive_wanted());
    assert_eq!(exclusive_size(), None);
    assert_eq!(stretched_size(), None);
    assert!(!has_pending_resize());
}

#[test]
fn allow_mode_switch_is_stripped_only_when_kept_windowed() {
    let flags = ALLOW_MODE_SWITCH | 0x40 | 0x800;
    assert_eq!(keep_flags(flags, true), 0x40 | 0x800);
    assert_eq!(keep_flags(flags, false), flags);
}

#[test]
fn dxgi_struct_layouts_match_windows_abi() {
    assert_eq!(std::mem::size_of::<ModeDesc>(), 28);
    assert_eq!(std::mem::size_of::<ModeDesc1>(), 32);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<OutputDesc>(), 96);
    #[cfg(target_pointer_width = "32")]
    assert_eq!(std::mem::size_of::<OutputDesc>(), 92);
    assert_eq!(std::mem::offset_of!(OutputDesc, desktop_left), 64);
    assert_eq!(std::mem::offset_of!(OutputDesc, monitor), 88);
}

#[test]
fn pane_display_modes_list_only_the_pane_size() {
    let raw = vec![
        mode(720, 576, 60000, 1001),
        mode(1280, 720, 60000, 1001),
        mode(1280, 720, 100000, 1000),
        mode(1920, 1080, 100000, 1000),
        mode(3440, 1440, 100000, 1000),
    ];
    // Only the pane's size, once per refresh rate, in ascending order: a saved low mode
    // (720x576) or one from another layout has nothing smaller to land on.
    let got = pane_display_modes(&raw, 1720, 1440);
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|m| (m.width, m.height) == (1720, 1440)));
    assert_eq!((got[0].refresh_num, got[1].refresh_num), (60000, 100000));
    // A pane the size of a real mode lists it once per rate, not twice.
    let exact = pane_display_modes(&raw, 1280, 720);
    assert_eq!(exact.len(), 2);
    assert!(exact.iter().all(|m| (m.width, m.height) == (1280, 720)));
    // Empty (unsupported format) stays empty.
    assert!(pane_display_modes(&[], 1720, 1440).is_empty());
    let raw1: Vec<ModeDesc1> = raw
        .iter()
        .map(|m| ModeDesc1 {
            width: m.width,
            height: m.height,
            refresh_num: m.refresh_num,
            refresh_den: m.refresh_den,
            format: m.format,
            scanline: m.scanline,
            scaling: m.scaling,
            stereo: 0,
        })
        .collect();
    let got1 = pane_display_modes1(&raw1, 1793, 1440);
    assert_eq!(got1.len(), 2);
    assert!(got1.iter().all(|m| (m.width, m.height) == (1793, 1440)));
}

#[test]
fn closest_mode_in_a_pane_is_the_pane() {
    // A saved low mode, one larger than the pane and "any size" all come back as the pane.
    for (want, real) in [
        ((720, 540), (720, 576)),
        ((2560, 1080), (2560, 1080)),
        ((0, 0), (3440, 1440)),
        ((1720, 1440), (1600, 1200)),
    ] {
        let mut c = real;
        closest_in_pane(want, &mut c, 1720, 1440);
        assert_eq!(c, (1720, 1440), "asked {want:?}");
    }
}

#[test]
fn stretched_frames_size_the_window_only_when_they_differ() {
    let pane = (1720, 1440);
    // A game borderless at 1024x768: a window the pane's size, frames stretched.
    assert_eq!(
        stretch_decision((1024, 768), (1720, 1440), pane, None),
        Stretch::Mismatch
    );
    // Once held at the frames' size, nothing more to do, even if the game later sizes
    // its buffers to that window (ResizeBuffers(0, 0)).
    assert_eq!(
        stretch_decision((1024, 768), (1024, 768), pane, Some((1024, 768))),
        Stretch::Fits
    );
    // Another resolution picked while held: the window follows it.
    assert_eq!(
        stretch_decision((1280, 960), (1024, 768), pane, Some((1024, 768))),
        Stretch::Mismatch
    );
    // The pane's resolution again: back to the pane.
    assert_eq!(
        stretch_decision((1720, 1440), (1024, 768), pane, Some((1024, 768))),
        Stretch::Release
    );
    // Frames the pane's size, or the game's own smaller window drawn 1:1: fine as it is.
    assert_eq!(
        stretch_decision((1720, 1440), (1720, 1440), pane, None),
        Stretch::Fits
    );
    assert_eq!(
        stretch_decision((1280, 720), (1280, 720), pane, None),
        Stretch::Fits
    );
    // A throwaway or splash swap chain, or a minimized window, says nothing.
    assert_eq!(
        stretch_decision((64, 64), (1720, 1440), pane, None),
        Stretch::Fits
    );
    assert_eq!(
        stretch_decision((1024, 768), (0, 0), pane, None),
        Stretch::Fits
    );
    // Frames larger than the pane (a saved native resolution): the window takes them too.
    assert_eq!(
        stretch_decision((3440, 1440), (1720, 1440), pane, None),
        Stretch::Mismatch
    );
}

#[test]
fn swapchain_fit_allows_single_resolution_change_and_return_to_pane() {
    let pane = (1720, 1440);
    let hwnd = 0x1001usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    // Single non-pane resolution change (e.g. from settings menu) applies immediately.
    assert_eq!(
        fit.step(hwnd, (1920, 1080), pane, pane, None, t0),
        SwapchainAction::Apply(Some((1920, 1080)))
    );
    // Redundant requests for the already-held size are ignored and don't count as flips.
    for i in 1..=10 {
        let t = t0 + Duration::from_millis(i * 16);
        assert_eq!(
            fit.step(
                hwnd,
                (1920, 1080),
                (1920, 1080),
                pane,
                Some((1920, 1080)),
                t
            ),
            SwapchainAction::Ignore
        );
    }
    // Returning to the pane releases immediately.
    assert_eq!(
        fit.step(
            hwnd,
            pane,
            (1920, 1080),
            pane,
            Some((1920, 1080)),
            t0 + Duration::from_millis(500)
        ),
        SwapchainAction::Apply(None)
    );
    // Redundant pane requests while already at pane are ignored.
    assert_eq!(
        fit.step(
            hwnd,
            pane,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(520)
        ),
        SwapchainAction::Ignore
    );
    // Switching to another resolution still works.
    assert_eq!(
        fit.step(
            hwnd,
            (1280, 720),
            pane,
            pane,
            None,
            t0 + Duration::from_millis(600)
        ),
        SwapchainAction::Apply(Some((1280, 720)))
    );
}

#[test]
fn swapchain_fit_backs_off_on_rapid_oscillation() {
    let pane = (1720, 1440);
    let alt = (1920, 1080);
    let hwnd = 0x2002usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    // Simulate ~50 Hz ResizeBuffers <-> async SetWindowPos oscillation.
    assert_eq!(
        fit.step(hwnd, alt, pane, pane, None, t0),
        SwapchainAction::Apply(Some(alt))
    );
    assert_eq!(
        fit.step(
            hwnd,
            pane,
            pane,
            pane,
            Some(alt),
            t0 + Duration::from_millis(13)
        ),
        SwapchainAction::Apply(None)
    );
    assert_eq!(
        fit.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(33)),
        SwapchainAction::Apply(Some(alt))
    );
    assert_eq!(
        fit.step(
            hwnd,
            pane,
            alt,
            pane,
            Some(alt),
            t0 + Duration::from_millis(53)
        ),
        SwapchainAction::BackOff
    );
    // Once backed off, further requests on the same window are ignored even after the window elapses.
    assert_eq!(
        fit.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(73)),
        SwapchainAction::Ignore
    );
    assert_eq!(
        fit.step(hwnd, alt, pane, pane, None, t0 + Duration::from_secs(10)),
        SwapchainAction::Ignore
    );

    // Oscillation starting while already held at a non-pane size also triggers BackOff
    // (even when the 4th transition itself is a non-pane request).
    let mut fit2 = SwapchainFit::new();
    assert_eq!(
        fit2.step(hwnd, pane, alt, pane, Some(alt), t0),
        SwapchainAction::Apply(None)
    );
    assert_eq!(
        fit2.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(20)),
        SwapchainAction::Apply(Some(alt))
    );
    assert_eq!(
        fit2.step(
            hwnd,
            pane,
            alt,
            pane,
            Some(alt),
            t0 + Duration::from_millis(40)
        ),
        SwapchainAction::Apply(None)
    );
    assert_eq!(
        fit2.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(60)),
        SwapchainAction::BackOff
    );
}

#[test]
fn swapchain_fit_allows_slow_back_and_forth() {
    let pane = (1720, 1440);
    let alt = (1920, 1080);
    let hwnd = 0x3003usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    // Legitimate menu changes spaced outside OSCILLATION_WINDOW never suppress swapchain_fit.
    for cycle in 0..5u64 {
        let t_stretch = t0 + Duration::from_secs(cycle * 10);
        let t_release = t_stretch + Duration::from_secs(5);
        assert_eq!(
            fit.step(hwnd, alt, pane, pane, None, t_stretch),
            SwapchainAction::Apply(Some(alt))
        );
        assert_eq!(
            fit.step(hwnd, pane, alt, pane, Some(alt), t_release),
            SwapchainAction::Apply(None)
        );
    }
}

#[test]
fn swapchain_fit_resets_only_for_new_or_destroyed_hwnd() {
    let pane = (1720, 1440);
    let alt = (1920, 1080);
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    // Suppress swapchain_fit on the first window.
    assert_eq!(
        fit.step(0x100, alt, pane, pane, None, t0),
        SwapchainAction::Apply(Some(alt))
    );
    assert_eq!(
        fit.step(
            0x100,
            pane,
            alt,
            pane,
            Some(alt),
            t0 + Duration::from_millis(20)
        ),
        SwapchainAction::Apply(None)
    );
    assert_eq!(
        fit.step(0x100, alt, pane, pane, None, t0 + Duration::from_millis(40)),
        SwapchainAction::Apply(Some(alt))
    );
    assert_eq!(
        fit.step(
            0x100,
            pane,
            alt,
            pane,
            Some(alt),
            t0 + Duration::from_millis(60)
        ),
        SwapchainAction::BackOff
    );

    // Destroying an unrelated secondary window does NOT lift suppression.
    fit.forget_window(0x999);
    assert_eq!(
        fit.step(0x100, alt, pane, pane, None, t0 + Duration::from_millis(80)),
        SwapchainAction::Ignore
    );

    // Destroying the tracked window clears suppression (even if Windows recycles the same HWND).
    fit.forget_window(0x100);
    assert_eq!(
        fit.step(
            0x100,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(100)
        ),
        SwapchainAction::Apply(Some(alt))
    );

    // Re-suppress and verify a different HWND also starts clean.
    assert_eq!(
        fit.step(
            0x100,
            pane,
            alt,
            pane,
            Some(alt),
            t0 + Duration::from_millis(120)
        ),
        SwapchainAction::Apply(None)
    );
    assert_eq!(
        fit.step(
            0x100,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(140)
        ),
        SwapchainAction::Apply(Some(alt))
    );
    assert_eq!(
        fit.step(
            0x100,
            pane,
            alt,
            pane,
            Some(alt),
            t0 + Duration::from_millis(160)
        ),
        SwapchainAction::BackOff
    );
    assert_eq!(
        fit.step(
            0x200,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(180)
        ),
        SwapchainAction::Apply(Some(alt))
    );
}

#[test]
fn swapchain_fit_ignores_transient_resize_and_cancels_cleanly() {
    let pane = (1720, 720);
    let alt = (1920, 1080);
    let hwnd = 0x4004usize;
    let chain = 0xA001usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    // A non-pane request arms pending without resizing immediately.
    assert_eq!(
        fit.request(hwnd, chain, alt, pane, pane, None, "DXGI", t0),
        SwapchainAction::Ignore
    );
    assert!(fit.has_pending());
    // 1 present at the non-pane size is not enough to settle.
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(13)
        ),
        None
    );
    assert!(fit.has_pending());
    // Reverting to pane size via ResizeBuffers(pane) cancels cleanly.
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            pane,
            pane,
            pane,
            None,
            "DXGI",
            t0 + Duration::from_millis(14)
        ),
        SwapchainAction::Ignore
    );
    assert!(!fit.has_pending());

    // Reverting via pane-sized present also cancels cleanly.
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            "DXGI",
            t0 + Duration::from_millis(100)
        ),
        SwapchainAction::Ignore
    );
    assert!(fit.has_pending());
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            pane,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(113)
        ),
        None
    );
    assert!(!fit.has_pending());

    // Explicit cancel (e.g. ResizeBuffers(0, 0) or swap chain destroyed) only clears its own chain.
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            "DXGI",
            t0 + Duration::from_millis(200)
        ),
        SwapchainAction::Ignore
    );
    assert_eq!(fit.cancel_pending(0xDEAD), None);
    assert!(fit.has_pending());
    assert_eq!(fit.cancel_pending(chain), Some(alt));
    assert!(!fit.has_pending());
}

#[test]
fn swapchain_fit_single_slow_frame_does_not_settle() {
    let pane = (1720, 720);
    let alt = (1920, 1080);
    let hwnd = 0x5005usize;
    let chain = 0xA002usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    assert_eq!(
        fit.request(hwnd, chain, alt, pane, pane, None, "DXGI", t0),
        SwapchainAction::Ignore
    );
    // Even if frame 1 hitched past RESIZE_SETTLE, 1 present must NOT confirm.
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(500)
        ),
        None
    );
    assert!(fit.has_pending());
    // 2nd present is still below RESIZE_SETTLE_FRAMES (3).
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(516)
        ),
        None
    );
    // Reverting on the next frame cancels without ever resizing the window.
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            pane,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(532)
        ),
        None
    );
    assert!(!fit.has_pending());
}

#[test]
fn swapchain_fit_confirms_persistent_size_and_releases_immediately() {
    let pane = (1720, 720);
    let alt = (1280, 720);
    let hwnd = 0x6006usize;
    let chain = 0xA003usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    assert_eq!(
        fit.request(hwnd, chain, alt, pane, pane, None, "DXGI", t0),
        SwapchainAction::Ignore
    );
    // Redundant identical request keeps the original pending timer.
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            "DXGI",
            t0 + Duration::from_millis(10)
        ),
        SwapchainAction::Ignore
    );
    // Presents before RESIZE_SETTLE elapses do not confirm even once >= 3 frames.
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(16)
        ),
        None
    );
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(32)
        ),
        None
    );
    assert_eq!(
        fit.on_present(
            hwnd,
            chain,
            alt,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(48)
        ),
        None
    );
    // Once both RESIZE_SETTLE and RESIZE_SETTLE_FRAMES are met, confirms and applies.
    assert_eq!(
        fit.on_present(hwnd, chain, alt, pane, pane, None, t0 + RESIZE_SETTLE),
        Some(("DXGI", SwapchainAction::Apply(Some(alt))))
    );
    assert!(!fit.has_pending());
    // Returning to pane size releases immediately without waiting.
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            pane,
            alt,
            pane,
            Some(alt),
            "DXGI",
            t0 + Duration::from_secs(1)
        ),
        SwapchainAction::Apply(None)
    );
}

#[test]
fn swapchain_fit_respects_pane_resize_grace_window() {
    let old_pane = (1720, 720);
    let mid_pane = (2000, 720);
    let new_pane = (2293, 720);
    let hwnd = 0x7007usize;
    let chain = 0xA004usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    // Pending resize is cancelled when a live pane resize happens.
    assert_eq!(
        fit.request(hwnd, chain, old_pane, new_pane, new_pane, None, "DXGI", t0),
        SwapchainAction::Ignore
    );
    assert!(fit.has_pending());
    assert_eq!(
        fit.note_pane_resized(t0 + Duration::from_millis(20)),
        Some(old_pane)
    );
    assert!(!fit.has_pending());

    // Stale intermediate drag size during the grace window does not arm swapchain_fit.
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            mid_pane,
            new_pane,
            new_pane,
            None,
            "DXGI",
            t0 + Duration::from_millis(50)
        ),
        SwapchainAction::Ignore
    );
    assert!(!fit.has_pending());

    // Returning to the new pane size still releases immediately even inside the grace window.
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            new_pane,
            old_pane,
            new_pane,
            Some(old_pane),
            "DXGI",
            t0 + Duration::from_millis(100)
        ),
        SwapchainAction::Apply(None)
    );

    // Once the grace window elapses, normal presentation confirmation works again.
    let t_after = t0 + Duration::from_millis(20) + STRETCH_SETTLE;
    assert_eq!(
        fit.request(
            hwnd,
            chain,
            (1280, 720),
            new_pane,
            new_pane,
            None,
            "DXGI",
            t_after
        ),
        SwapchainAction::Ignore
    );
    assert!(fit.has_pending());
}

#[test]
fn swapchain_fit_multi_swapchain_and_forget_window() {
    let pane = (1720, 720);
    let alt = (1920, 1080);
    let hwnd = 0x8008usize;
    let chain_a = 0xA010usize;
    let chain_b = 0xA020usize;
    let t0 = Instant::now();
    let mut fit = SwapchainFit::new();

    assert_eq!(
        fit.request(hwnd, chain_a, alt, pane, pane, None, "DXGI", t0),
        SwapchainAction::Ignore
    );
    // Presents on another swap chain at the same size do not count toward chain_a's settle.
    for i in 1..=5u64 {
        assert_eq!(
            fit.on_present(
                hwnd,
                chain_b,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(i * 100)
            ),
            None
        );
    }
    assert!(fit.has_pending());
    // Another swap chain on the same HWND presenting pane size cancels pending cleanly.
    assert_eq!(
        fit.on_present(
            hwnd,
            chain_b,
            pane,
            pane,
            pane,
            None,
            t0 + Duration::from_millis(600)
        ),
        None
    );
    assert!(!fit.has_pending());

    // forget_window clears pending only for the destroyed HWND.
    assert_eq!(
        fit.request(
            hwnd,
            chain_a,
            alt,
            pane,
            pane,
            None,
            "Direct3D 9",
            t0 + Duration::from_secs(1)
        ),
        SwapchainAction::Ignore
    );
    fit.forget_window(0x9999);
    assert!(fit.has_pending());
    fit.forget_window(hwnd);
    assert!(!fit.has_pending());
}

#[test]
fn dxgi_output_hooks_install_on_real_adapter() {
    let _ = com::load("dxgi.dll");
    let n = install_dxgi_output();
    // On a headless/software-only machine with no outputs this may be 0; whenever a
    // real output exists we must have hooked GetDesc + GetDisplayModeList + FindClosest.
    if OUTPUT_HOOKS.get_desc.get().is_some() {
        assert!(OUTPUT_HOOKS.modes.get().is_some());
        assert!(OUTPUT_HOOKS.closest.get().is_some());
        let _ = n;
    }
}

#[test]
fn composition_swapchain_rejected_only_in_pane() {
    assert_eq!(
        swapchain::reject_composition_swapchain(true, false),
        Some(swapchain::DXGI_ERROR_UNSUPPORTED)
    );
    assert_eq!(swapchain::DXGI_ERROR_UNSUPPORTED, 0x887A_0004_u32 as i32);
    assert_eq!(swapchain::reject_composition_swapchain(false, false), None);
    // Asked for again with no other swap chain made: the game has no fallback.
    assert_eq!(swapchain::reject_composition_swapchain(true, true), None);
}

#[test]
fn finish_create_resets_composition_refused_but_made_swap_does_not() {
    let _guard = FullscreenTestGuard::new();
    let swap = 0x5555_7890usize;
    STATE
        .atomics
        .composition_refused
        .store(true, Ordering::Release);

    made_swap(swap, 0);
    assert!(
        STATE.atomics.composition_refused.load(Ordering::Acquire),
        "made_swap must not clear composition_refused"
    );

    finish_create(swap, 0, false, None);
    assert!(
        !STATE.atomics.composition_refused.load(Ordering::Acquire),
        "finish_create must clear composition_refused"
    );

    STATE.reset();
    assert!(!STATE.atomics.composition_refused.load(Ordering::Acquire));
}
