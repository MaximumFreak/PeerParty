//! Leaf GPU compositor pane state, cached bitmap/cursor textures, and Win32/D3D11 helpers
//! shared by `renderer`, `draw`, and `render_loop::frame_sync` without import cycles.

use std::sync::Arc;

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11BlendState, ID3D11DepthStencilState, ID3D11Device, ID3D11RasterizerState,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
};
use peerparty_base::com::dxgi::Luid;
use peerparty_protocol::session::PaneRect;
use windows_sys::Win32::Foundation::HWND;

use super::display::Opened;
use super::types::{FULL_UV, PaneDraw, PaneToast, SharedSurface, wide};
use crate::frame_plan::PresentationCadence as Shown;

/// Independent per-backend failure latches so a broken swap-chain path is not retried
/// every frame (both may trip if both DirectComposition and HWND flip fail).
#[derive(Default)]
pub(super) struct SwapFallbacks {
    pub(super) dcomp_failed: bool,
    pub(super) hwnd_flip_failed: bool,
}

/// Explicit D3D11 pipeline states bound on every compositor draw so injected overlays
/// cannot leave dirty blend, depth, rasterizer, or sampler state.
pub(super) struct PipelineStates {
    pub(super) depth: ComPtr<ID3D11DepthStencilState>,
    pub(super) raster: ComPtr<ID3D11RasterizerState>,
    pub(super) raster_scissor: ComPtr<ID3D11RasterizerState>,
    pub(super) cursor_blend: ComPtr<ID3D11BlendState>,
    pub(super) blend: ComPtr<ID3D11BlendState>,
    pub(super) sampler: ComPtr<ID3D11SamplerState>,
    pub(super) sampler_nearest: ComPtr<ID3D11SamplerState>,
}

/// Creates the immutable D3D11 pipeline state objects shared across compositor passes.
pub(super) fn create_pipeline_states(dev: &ComPtr<ID3D11Device>) -> Option<PipelineStates> {
    // D3D11_BLEND_DESC: opaque overwrite on render target 0, all colour channels on.
    let mut blend_desc = [0u32; 2 + 8 * 8];
    blend_desc[2] = 0; // BlendEnable = FALSE
    blend_desc[3] = 2; // SrcBlend ONE
    blend_desc[4] = 1; // DestBlend ZERO
    blend_desc[5] = 1; // BlendOp ADD
    blend_desc[6] = 2; // SrcBlendAlpha ONE
    blend_desc[7] = 1; // DestBlendAlpha ZERO
    blend_desc[8] = 1; // BlendOpAlpha ADD
    blend_desc[9] = 0xf; // RenderTargetWriteMask ALL
    // Premultiplied alpha blend for GPU virtual cursor quads.
    let mut cursor_blend_desc = [0u32; 2 + 8 * 8];
    cursor_blend_desc[2] = 1; // BlendEnable = TRUE
    cursor_blend_desc[3] = 2; // SrcBlend ONE
    cursor_blend_desc[4] = 6; // DestBlend INV_SRC_ALPHA
    cursor_blend_desc[5] = 1; // BlendOp ADD
    cursor_blend_desc[6] = 2; // SrcBlendAlpha ONE
    cursor_blend_desc[7] = 6; // DestBlendAlpha INV_SRC_ALPHA
    cursor_blend_desc[8] = 1; // BlendOpAlpha ADD
    cursor_blend_desc[9] = 0xf; // RenderTargetWriteMask ALL
    // D3D11_RASTERIZER_DESC: solid, no culling, depth clip on, scissor off/on.
    let raster_desc: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 0, 0, 0];
    let raster_scissor_desc: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 1, 0, 0];
    // D3D11_DEPTH_STENCIL_DESC: depth and stencil off (valid comparison functions).
    let depth_desc: [u32; 13] = [0, 0, 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8];
    // D3D11_SAMPLER_DESC: bilinear, clamped.
    let mut sampler_desc = [0u32; 13];
    sampler_desc[0] = 0x15;
    sampler_desc[1] = 3;
    sampler_desc[2] = 3;
    sampler_desc[3] = 3;
    sampler_desc[5] = 1;
    sampler_desc[6] = 1;
    sampler_desc[12] = f32::MAX.to_bits();
    // D3D11_SAMPLER_DESC: nearest-neighbor (D3D11_FILTER_MIN_MAG_MIP_POINT), clamped.
    let mut sampler_nearest_desc = sampler_desc;
    sampler_nearest_desc[0] = 0x00;

    Some(PipelineStates {
        blend: dev.create_blend_state(&blend_desc).ok()?,
        cursor_blend: dev.create_blend_state(&cursor_blend_desc).ok()?,
        depth: dev.create_depth_stencil_state(&depth_desc).ok()?,
        raster: dev.create_rasterizer_state(&raster_desc).ok()?,
        raster_scissor: dev.create_rasterizer_state(&raster_scissor_desc).ok()?,
        sampler: dev.create_sampler_state(&sampler_desc).ok()?,
        sampler_nearest: dev.create_sampler_state(&sampler_nearest_desc).ok()?,
    })
}

pub(in crate::gpu) fn client_size(hwnd: HWND) -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    // SAFETY: `RECT` is a plain-old-data Win32 struct valid when zero-initialized.
    let mut r = unsafe { std::mem::zeroed() };
    // SAFETY: `hwnd` is the compositor window handle and `r` is a valid out-pointer.
    if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
        return (0, 0);
    }
    (
        (r.right - r.left).max(0) as u32,
        (r.bottom - r.top).max(0) as u32,
    )
}

/// Notes once when an external OSD hook DLL (such as RTSS) is loaded in the compositor
/// process so diagnostics immediately show it.
pub(in crate::gpu) fn note_external_osd() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    static NOTED: AtomicBool = AtomicBool::new(false);
    if NOTED.load(Ordering::Relaxed) {
        return;
    }
    for dll in ["RTSSHooks64.dll", "RTSSHooks.dll"] {
        let w = wide(dll);
        // SAFETY: `w` is a NUL-terminated UTF-16 DLL name passed to `GetModuleHandleW`.
        if !unsafe { GetModuleHandleW(w.as_ptr()) }.is_null() {
            if !NOTED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "peerparty: session: {dll} is loaded in the compositor process; pipeline state is rebound every frame"
                );
            }
            return;
        }
    }
}

pub(super) struct CursorTex {
    // Declared before `_tex` so the SRV releases before the texture it views.
    pub(super) srv: ComPtr<ID3D11ShaderResourceView>,
    pub(super) _tex: ComPtr<ID3D11Texture2D>,
    pub(super) shape_gen: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) hot_x: i32,
    pub(super) hot_y: i32,
    pub(super) is_fallback: bool,
    pub(super) accent: [u8; 4],
}

/// Crisp 24x24 BGRA8 pointer arrow with white fill and player-accent colored outline
/// (`accent` is `[r, g, b, a]`), hotspot at `(1, 1)`.
pub(super) fn fallback_arrow_bgra(accent: [u8; 4]) -> Vec<u8> {
    const W: usize = 24;
    const H: usize = 24;
    const MASK: [&str; H] = [
        "XX......................",
        "XWX.....................",
        "XWWX....................",
        "XWWWX...................",
        "XWWWWX..................",
        "XWWWWWX.................",
        "XWWWWWWX................",
        "XWWWWWWWX...............",
        "XWWWWWWWWX..............",
        "XWWWWWWWWWX.............",
        "XWWWWWWWWWWX............",
        "XWWWWWWWWWWWX...........",
        "XWWWWWWWWWWWWX..........",
        "XWWWWWWWWWWWWWX.........",
        "XWWWWWWXXXXXXXX.........",
        "XWWWWWWX................",
        "XWWXWWWX................",
        "XWX.XWWWX...............",
        "XX..XWWWX...............",
        ".....XWWWX..............",
        ".....XWWWX..............",
        "......XWWX..............",
        "......XXX...............",
        "........................",
    ];
    let mut out = vec![0u8; W * H * 4];
    for (y, row) in MASK.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate() {
            let i = (y * W + x) * 4;
            let Some(px) = out.get_mut(i..i + 4) else {
                continue;
            };
            match ch {
                b'W' => px.copy_from_slice(&[255, 255, 255, 255]),
                b'X' => px.copy_from_slice(&[accent[2], accent[1], accent[0], 255]),
                _ => {}
            }
        }
    }
    out
}

/// Cached dynamic GPU texture for a pane's corner toast or performance HUD bitmap.
pub(super) struct ToastTex {
    // Declared before `tex` so the SRV releases before the texture it views.
    pub(super) srv: ComPtr<ID3D11ShaderResourceView>,
    pub(super) tex: ComPtr<ID3D11Texture2D>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) src: Arc<PaneToast>,
}

/// A pane on the drawing thread.
pub(in crate::gpu) struct Pane {
    pub(in crate::gpu) draw: PaneDraw,
    pub(in crate::gpu) opened: Option<Opened>,
    /// The set before `opened`, its last frame shown until `opened` has one of its own
    /// (a copy's new set, after a resize, comes a frame or so before its first frame).
    pub(in crate::gpu) previous: Option<Opened>,
    /// The surface couldn't be opened here (another adapter): not tried again.
    pub(in crate::gpu) failed: Option<Arc<SharedSurface>>,
    /// The adapter that surface's textures are on, when it isn't the device's.
    pub(in crate::gpu) failed_on: Option<Luid>,
    /// How its frames were shown lately (`Shown`).
    pub(in crate::gpu) shown: Shown,
    /// Cached GPU virtual cursor texture for this pane (multi-mouse mode).
    pub(in crate::gpu) cursor_tex: Option<CursorTex>,
    /// Last `FastMouseBlock::generation()` drawn for this pane.
    pub(in crate::gpu) last_cursor_gen: u32,
    /// Cached GPU texture for `draw.toast`.
    pub(in crate::gpu) toast_tex: Option<ToastTex>,
    /// Cached GPU texture for `draw.hud`.
    pub(in crate::gpu) hud_tex: Option<ToastTex>,
}

impl Default for Pane {
    fn default() -> Pane {
        Pane {
            draw: PaneDraw {
                dest: PaneRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                pane: PaneRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                uv: FULL_UV,
                z: 0,
                rotation: 0,
                sharpen: false,
                ring: None,
                surface: None,
                input: None,
                accent: [0x5b, 0x8d, 0xef, 0xff],
                toast: None,
                hud: None,
                preview: false,
            },
            opened: None,
            previous: None,
            failed: None,
            failed_on: None,
            shown: Shown::default(),
            cursor_tex: None,
            last_cursor_gen: 0,
            toast_tex: None,
            hud_tex: None,
        }
    }
}

impl Pane {
    /// The set drawn: the newest one with a frame (the previous one until the new one
    /// has its first).
    pub(in crate::gpu) fn shown(&self) -> Option<&Opened> {
        self.opened
            .as_ref()
            .filter(|o| o.last.is_some())
            .or(self.previous.as_ref())
            .or(self.opened.as_ref())
    }
}
