use std::sync::Arc;

use peerparty_base::com::d3d11::{
    ID3D11Fence, ID3D11ShaderResourceView, ID3D11Texture2D, ID3DBlob,
};
use peerparty_base::com::dxgi::{
    IDXGIFactory1, IDXGIFactory1Ext, IDXGIFactory2, IDXGIFactory5, IDXGIOutput6,
};
use peerparty_base::com::{ComIid, ComPtr, Guid};
use peerparty_base::sync::Mutex;
use peerparty_protocol::frame_ring::SLOTS;
use peerparty_protocol::session::PaneRect;
use windows_sys::Win32::Foundation::{HANDLE, HWND};

pub(super) use peerparty_base::com::dxgi::Luid;

use super::types::{SharedSurface, WakeHandle, system_proc};

// --- The drawing thread ----------------------------------------------------------------

/// Present's answer when the window can't be seen.
pub(super) const DXGI_STATUS_OCCLUDED: i32 = 0x087A_0001;
/// Present's flag for asking whether it could be seen, presenting nothing.
pub(super) const DXGI_PRESENT_TEST: u32 = 1;
/// Present's flag allowing tearing / immediate scanout with `sync_interval == 0` on
/// non-DirectComposition flip-model swap chains.
pub(super) const DXGI_PRESENT_ALLOW_TEARING: u32 = 0x200;
/// Swap chain flag for a frame-latency waitable handle (`IDXGISwapChain2`).
pub(super) const DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT: u32 = 0x40;
/// Swap chain flag enabling `DXGI_PRESENT_ALLOW_TEARING` on HWND flip-model swap chains.
pub(super) const DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: u32 = 0x800;
/// How often an occluded window is asked whether it can be seen again.
pub(super) const OCCLUDED_RETRY: std::time::Duration = std::time::Duration::from_millis(250);
/// Win32 `WAIT_OBJECT_0`.
pub(super) const WAIT_OBJECT_0: u32 = 0;
/// Consecutive frame-latency waitable timeouts before resetting the swap chain/device.
pub(super) const MAX_WAIT_TIMEOUTS: u32 = 5;
/// Present duration above which a stall is logged to the session's hook logs.
pub(super) const PRESENT_STALL_MS: u128 = 200;

pub(super) use crate::frame_plan::{late_latch_window, want_composition};

/// DXGI `Present(sync_interval, flags)` arguments: tearing is only legal when
/// `sync_interval == 0` on an HWND flip-model swap chain created with `ALLOW_TEARING`.
pub(super) fn present_args(
    sync_interval: u32,
    composition: bool,
    allow_tearing: bool,
) -> (u32, u32) {
    let interval = sync_interval.min(4);
    let flags = if interval == 0 && !composition && allow_tearing {
        DXGI_PRESENT_ALLOW_TEARING
    } else {
        0
    };
    (interval, flags)
}

pub(super) const HLSL: &str = r#"
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    V o;
    float2 uv = float2(id & 1, id >> 1);
    o.uv = uv;
    o.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}
Texture2D t : register(t0);
SamplerState s : register(s0);
cbuffer Pane : register(b0) {
    uint input;      // 0 sRGB-encoded, 1 scRGB (linear), 2 HDR10 (PQ, BT.2020), 3 linear SDR (hardware-decoded _SRGB SRV)
    uint output;     // the window's: 0 sRGB-encoded (an SDR display), 1 scRGB (an HDR one)
    float sdr_white; // where SDR white goes on an HDR display, in scRGB (1.0 = 80 nits)
    float hdr_white; // the nits of an HDR frame shown as white on an SDR display
    float4 uv_rect;  // (u0, v0, u1 - u0, v1 - v0) source sub-rectangle
    float2 src_inv;  // (1 / src_w, 1 / src_h) texel step for contrast-adaptive sharpening
    float sharpen;   // 0 = plain bilinear, >0 = CAS sharpening strength when upscaling
    uint rotation;   // 0 = 0°, 1 = 90° CW, 2 = 180°, 3 = 270° CW
};
float3 srgb_decode(float3 e) {
    e = saturate(e);
    return e <= 0.04045 ? e / 12.92 : pow((e + 0.055) / 1.055, 2.4);
}
float3 srgb_encode(float3 c) {
    c = saturate(c);
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}
// SMPTE ST 2084's EOTF: PQ code values to nits.
float3 pq_nits(float3 p) {
    float3 e = pow(saturate(p), 1.0 / 78.84375);
    return 10000.0 * pow(max(e - 0.8359375, 0) / (18.8515625 - 18.6875 * e), 1.0 / 0.1593017578125);
}
// Linear BT.2020 to BT.709 primaries (out-of-gamut colour goes negative, which scRGB keeps).
static const float3x3 BT2020_TO_709 = {
     1.660491, -0.587641, -0.072850,
    -0.124550,  1.132900, -0.008349,
    -0.018151, -0.100579,  1.118730 };
// HDR highlights brought under SDR white: untouched to 0.8, then rolled off toward 1.0,
// by the brightest channel so hues don't shift.
float3 roll_off(float3 c) {
    float m = max(max(c.r, c.g), c.b);
    if (m <= 0.8) return c;
    float k = (m - 0.8) / 0.2;
    return c * ((0.8 + 0.2 * k / (1 + k)) / m);
}
// A game's stray NaN pixel black, an infinite one the largest half (by bits: the
// compiler may assume no NaN in float compares).
float3 finite(float3 c) {
    uint3 b = asuint(c) & 0x7fffffff;
    c = b > 0x7f800000 ? 0 : c;
    return clamp(c, -65504.0, 65504.0);
}
// Single-pass 5-tap Contrast Adaptive Sharpening (CAS) bounded strictly inside the
// local [min, max] neighborhood so upscaled panes stay crisp with zero haloing or NaNs,
// and flat areas remain bit-identical. Works on both [0, 1] SDR/PQ and >1 scRGB HDR.
float3 sample_src(float2 uv) {
    float3 c = t.Sample(s, uv).rgb;
    return input == 1 ? finite(c) : c;
}
float3 sample_cas(float2 uv) {
    float3 e = sample_src(uv);
    if (sharpen <= 0.0) return e;
    float2 uv_min = uv_rect.xy + src_inv * 0.5;
    float2 uv_max = max(uv_min, uv_rect.xy + uv_rect.zw - src_inv * 0.5);
    float3 b = sample_src(clamp(uv + float2(0, -src_inv.y), uv_min, uv_max));
    float3 d = sample_src(clamp(uv + float2(-src_inv.x, 0), uv_min, uv_max));
    float3 f = sample_src(clamp(uv + float2(src_inv.x, 0), uv_min, uv_max));
    float3 h = sample_src(clamp(uv + float2(0, src_inv.y), uv_min, uv_max));
    float3 mn = min(e, min(min(b, d), min(f, h)));
    float3 mx = max(e, max(max(b, d), max(f, h)));
    float3 peak = max(mx, 1.0);
    float3 amp = saturate(min(max(mn, 0.0), max(peak - mx, 0.0)) / max(mx, 1e-5));
    float3 w = -sqrt(amp) * (sharpen * 0.2);
    return clamp((e + (b + d + f + h) * w) / (1.0 + 4.0 * w), mn, mx);
}
float4 ps(V i) : SV_Target {
    float2 q = i.uv;
    if (rotation == 1) q = float2(i.uv.y, 1.0 - i.uv.x);
    else if (rotation == 2) q = float2(1.0 - i.uv.x, 1.0 - i.uv.y);
    else if (rotation == 3) q = float2(1.0 - i.uv.y, i.uv.x);
    float2 uv = uv_rect.xy + q * uv_rect.zw;
    float3 c = sample_cas(uv);
    if (input == 0) return float4(output == 1 ? srgb_decode(c) * sdr_white : c, 1);
    if (input == 3) return float4(output == 1 ? c * sdr_white : srgb_encode(c), 1);
    float3 nits = input == 2 ? mul(BT2020_TO_709, pq_nits(c)) : c * 80.0;
    if (output == 1) return float4(nits / 80.0, 1);
    return float4(srgb_encode(roll_off(max(nits, 0) / hdr_white)), 1);
}
float4 cursor_ps(V i) : SV_Target {
    float4 c = t.Sample(s, i.uv);
    if (input == 1) {
        if (output == 1) {
            if (c.a <= 0.0001) return float4(0, 0, 0, 0);
            float3 straight = saturate(c.rgb / c.a);
            return float4(srgb_decode(straight) * sdr_white * c.a, c.a);
        }
        return c;
    }
    float3 rgb = output == 1 ? srgb_decode(c.rgb) * sdr_white : c.rgb;
    return float4(rgb * c.a, c.a);
}
"#;

/// A pane's `cbuffer Pane` (48 bytes, 16-byte aligned for D3D11).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct PaneParams {
    pub(super) input: u32,
    pub(super) output: u32,
    pub(super) sdr_white: f32,
    pub(super) hdr_white: f32,
    pub(super) uv_rect: [f32; 4],
    pub(super) src_inv: [f32; 2],
    pub(super) sharpen: f32,
    pub(super) rotation: u32,
}

pub(super) use crate::frame_plan::HDR_WHITE_NITS;

/// How a frame's values are encoded, for `cbuffer Pane`'s `input`: from its colour space,
/// and its SRV format (a float frame is linear light whatever it said; a typed `_SRGB`
/// SRV is already hardware-decoded to linear SDR).
pub(super) fn input_of(format: u32, color_space: u32) -> u32 {
    crate::frame_plan::input_encoding(format, color_space, true)
}

pub(super) fn compile(entry: &std::ffi::CStr, target: &std::ffi::CStr) -> Option<Vec<u8>> {
    type Compile = unsafe extern "system" fn(
        *const u8,
        usize,
        *const i8,
        usize,
        usize,
        *const i8,
        *const i8,
        u32,
        u32,
        *mut usize,
        *mut usize,
    ) -> i32;
    // SAFETY: `D3DCompile` from `d3dcompiler_47.dll` in System32 matches the `Compile` signature.
    let f: Compile =
        unsafe { std::mem::transmute(system_proc("d3dcompiler_47.dll", c"D3DCompile")?) };
    let (mut code, mut errors) = (0usize, 0usize);
    // SAFETY: `HLSL`, `entry`, and `target` are valid for the call and out-pointers are stack locals.
    let hr = unsafe {
        f(
            HLSL.as_ptr(),
            HLSL.len(),
            std::ptr::null(),
            0,
            0,
            entry.as_ptr(),
            target.as_ptr(),
            0,
            0,
            &mut code,
            &mut errors,
        )
    };
    // SAFETY: `errors` is either 0 or an owned `ID3DBlob` returned by `D3DCompile`.
    let _errors = unsafe { ComPtr::<ID3DBlob>::from_raw(errors) };
    if hr < 0 {
        return None;
    }
    // SAFETY: On success `D3DCompile` returns an owned `ID3DBlob` pointer in `code`.
    let code = unsafe { ComPtr::<ID3DBlob>::from_raw(code) }?;
    Some(code.as_bytes().to_vec())
}

/// The format a pixel frame's dynamic texture is created as: UNORM, also for an sRGB one,
/// so sRGB-encoded values stay so and the shader decodes them when it needs linear light.
pub(super) fn view_format(format: u32) -> u32 {
    match format {
        27 | 29 => 28,
        90 | 91 => 87,
        92 | 93 => 88,
        23 => 24,
        9 => 10,
        f => f,
    }
}

/// The SRV format for an opened shared texture: typeless shared textures are viewed as
/// UNORM/FLOAT (no hardware sRGB decode), while typed `_SRGB` shared textures (e.g. a
/// D3D11 virtual swapchain) must keep their `_SRGB` view format because D3D11 rejects a
/// `_UNORM` SRV on a typed `_SRGB` texture.
pub(super) fn shared_srv_format(format: u32) -> u32 {
    match format {
        27 => 28,
        90 => 87,
        92 => 88,
        23 => 24,
        9 => 10,
        f => f,
    }
}

/// A copy's textures opened on the device.
pub(super) struct Opened {
    pub(super) surface: Arc<SharedSurface>,
    // Declared before `tex` so SRVs release before the textures they view.
    pub(super) srv: [Option<ComPtr<ID3D11ShaderResourceView>>; SLOTS],
    pub(super) tex: [Option<ComPtr<ID3D11Texture2D>>; SLOTS],
    pub(super) content: Option<ComPtr<ID3D11Fence>>,
    /// Last `content` fence value armed with `SetEventOnCompletion` on the session's frame event.
    pub(super) armed_fence: u64,
    /// Highest `content` fence value submitted to `ID3D11DeviceContext4::Wait` (or completed)
    /// for this surface set; prevents stacking multiple in-flight GPU waits on a slow copy.
    pub(super) last_submitted_fence: u64,
    /// Remaining presents during which this pane uses strict CPU-completed fence checks
    /// after a `Present` or waitable stall occurred while it had an active GPU fence wait.
    pub(super) stall_cooldown: u8,
    /// Whether the most recent `Present` submitted a GPU fence wait for this pane
    /// (cleared once the latency waitable signals or a waitable timeout consumes it).
    pub(super) last_present_waited: bool,
    pub(super) release: Option<ComPtr<ID3D11Fence>>,
    pub(super) released: u64,
    /// `cbuffer Pane`'s `input` for its frames.
    pub(super) input: u32,
    /// Frames as pixels: uploaded into `tex[0]`, and the slot and sequence it holds.
    pub(super) pixels: bool,
    pub(super) uploaded: Option<(usize, u32)>,
    /// The slot and sequence last drawn.
    pub(super) last: Option<(usize, u32)>,
}

#[derive(Default)]
pub(super) struct DisplayProbeScratch {
    paths: Vec<windows_sys::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<windows_sys::Win32::Devices::Display::DISPLAYCONFIG_MODE_INFO>,
}

pub(super) struct DisplayProbe {
    pub(super) monitor: std::sync::atomic::AtomicUsize,
    pub(super) dirty: std::sync::atomic::AtomicBool,
    paused: std::sync::atomic::AtomicBool,
    stop: std::sync::atomic::AtomicBool,
    probe_now: std::sync::atomic::AtomicBool,
    wake: Mutex<Option<Arc<WakeHandle>>>,
    wake_lock: std::sync::Mutex<()>,
    wake_cv: std::sync::Condvar,
    pub(super) seen: Mutex<Option<(usize, Display)>>,
}

impl Drop for DisplayProbe {
    fn drop(&mut self) {
        self.stop();
    }
}

impl DisplayProbe {
    #[expect(dead_code, reason = "used by callers without a wake handle")]
    pub(super) fn start(monitor: usize) -> Arc<DisplayProbe> {
        DisplayProbe::start_with_wake(monitor, Display::SDR, None)
    }

    pub(super) fn start_with_wake(
        monitor: usize,
        initial: Display,
        wake: Option<Arc<WakeHandle>>,
    ) -> Arc<DisplayProbe> {
        let p = Arc::new(DisplayProbe {
            monitor: monitor.into(),
            dirty: std::sync::atomic::AtomicBool::new(false),
            paused: std::sync::atomic::AtomicBool::new(false),
            stop: std::sync::atomic::AtomicBool::new(false),
            probe_now: std::sync::atomic::AtomicBool::new(false),
            wake: Mutex::new(wake),
            wake_lock: std::sync::Mutex::new(()),
            wake_cv: std::sync::Condvar::new(),
            seen: Mutex::new(None),
        });
        let weak = Arc::downgrade(&p);
        let _ = std::thread::Builder::new()
            .name("peerparty-display-probe".into())
            .spawn(move || {
                let mut scratch = DisplayProbeScratch::default();
                let mut last = Some((monitor, initial));
                loop {
                    let Some(p) = weak.upgrade() else { break };
                    {
                        let guard = match p.wake_lock.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        if p.paused.load(std::sync::atomic::Ordering::Acquire)
                            && !p.stop.load(std::sync::atomic::Ordering::Acquire)
                            && !p.probe_now.load(std::sync::atomic::Ordering::Acquire)
                        {
                            let _guard = p.wake_cv.wait_while(guard, |_| {
                                !p.stop.load(std::sync::atomic::Ordering::Acquire)
                                    && !p.probe_now.load(std::sync::atomic::Ordering::Acquire)
                                    && p.paused.load(std::sync::atomic::Ordering::Acquire)
                            });
                        } else {
                            let _guard = p.wake_cv.wait_timeout_while(
                                guard,
                                std::time::Duration::from_secs(5),
                                |_| {
                                    !p.stop.load(std::sync::atomic::Ordering::Acquire)
                                        && !p.probe_now.load(std::sync::atomic::Ordering::Acquire)
                                },
                            );
                        }
                    }
                    if p.stop.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    let forced = p.probe_now.swap(false, std::sync::atomic::Ordering::AcqRel);
                    if !forced && p.paused.load(std::sync::atomic::Ordering::Acquire) {
                        continue;
                    }
                    let m = p.monitor.load(std::sync::atomic::Ordering::Acquire);
                    let d = display_of_with(m, &mut scratch);
                    if last != Some((m, d)) {
                        last = Some((m, d));
                        *p.seen.lock() = Some((m, d));
                        p.dirty.store(true, std::sync::atomic::Ordering::Release);
                        let wake = p.wake.lock().clone();
                        if let Some(w) = wake {
                            w.signal();
                        }
                    }
                }
            });
        p
    }

    pub(super) fn set_paused(&self, paused: bool) {
        let was = self
            .paused
            .swap(paused, std::sync::atomic::Ordering::AcqRel);
        if was && !paused {
            self.notify_change();
        }
    }

    pub(super) fn set_monitor(&self, monitor: usize) {
        self.monitor
            .store(monitor, std::sync::atomic::Ordering::Release);
        self.notify_change();
    }

    pub fn notify_change(&self) {
        self.probe_now
            .store(true, std::sync::atomic::Ordering::Release);
        let _guard = match self.wake_lock.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        self.wake_cv.notify_all();
    }

    pub(super) fn stop(&self) {
        *self.wake.lock() = None;
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let _guard = match self.wake_lock.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        self.wake_cv.notify_all();
    }

    /// The newest look at `monitor` since the last call, if there is one.
    pub(super) fn take(&self, monitor: usize) -> Option<Display> {
        if !self.dirty.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return None;
        }
        self.seen
            .lock()
            .take()
            .filter(|(m, _)| *m == monitor)
            .map(|(_, d)| d)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Display {
    pub(super) hdr: bool,
    pub(super) sdr_white: f32,
    pub(super) refresh_hz: u32,
}

impl Display {
    pub(super) const SDR: Display = Display {
        hdr: false,
        sdr_white: 1.0,
        refresh_hz: 60,
    };

    /// The swap chain's format and colour space for it: 16-bit float scRGB on an HDR
    /// display, 8-bit BGRA sRGB otherwise.
    pub(super) fn swap_format(&self) -> (u32, u32) {
        if self.hdr {
            (10, peerparty_protocol::frame_ring::COLOR_SPACE_SCRGB)
        } else {
            (87, peerparty_protocol::frame_ring::COLOR_SPACE_SRGB)
        }
    }

    /// `cbuffer Pane` for a pane of frames encoded as `input` with source UV `[u0, v0, u1, v1]`,
    /// source texture dimensions `src_size`, destination pixel rect `dest`, and whether
    /// Contrast Adaptive Sharpening is enabled when upscaling.
    pub(super) fn params(
        &self,
        input: u32,
        uv: [f32; 4],
        src_size: (u32, u32),
        dest: PaneRect,
        sharpen_on: bool,
        rotation: u8,
    ) -> PaneParams {
        let rot = u32::from(rotation & 3);
        let sharpen =
            crate::frame_plan::cas_strength_for_pane(uv, src_size, dest, sharpen_on, rotation);
        PaneParams {
            input,
            output: u32::from(self.hdr),
            sdr_white: self.sdr_white,
            hdr_white: HDR_WHITE_NITS,
            uv_rect: [uv[0], uv[1], uv[2] - uv[0], uv[3] - uv[1]],
            src_inv: crate::frame_plan::texel_step(src_size),
            sharpen,
            rotation: rot,
        }
    }
}

/// Queries `IDXGIFactory5::CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING)`.
pub(super) fn query_allow_tearing(factory: &ComPtr<IDXGIFactory1>) -> bool {
    let Some(f5) = factory.query::<IDXGIFactory5>() else {
        return false;
    };
    // DXGI_FEATURE_PRESENT_ALLOW_TEARING = 0.
    f5.check_feature_support_u32(0)
        .is_some_and(|allow| allow != 0)
}

/// What `monitor` shows, from a fresh factory (an old one's outputs keep the colour space
/// they had when it was made).
pub(super) fn display_of(monitor: usize) -> Display {
    let mut scratch = DisplayProbeScratch::default();
    display_of_with(monitor, &mut scratch)
}

/// What `monitor` shows, reusing `scratch` buffers across polls.
pub(super) fn display_of_with(monitor: usize, scratch: &mut DisplayProbeScratch) -> Display {
    let Some(f) = factory() else {
        return Display::SDR;
    };
    let mut found = None;
    'adapters: for a in 0..16u32 {
        let Some(adapter) = f.enum_adapters1(a) else {
            break;
        };
        for o in 0..16u32 {
            let Some(output) = adapter.enum_outputs(o) else {
                break;
            };
            let Some(out6) = output.query::<IDXGIOutput6>() else {
                continue;
            };
            if let Ok(d) = out6.desc1()
                && d.monitor == monitor
            {
                found = Some(d);
                break 'adapters;
            }
        }
    }
    let Some(d) = found else { return Display::SDR };
    // DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020: Windows' HDR mode.
    let hdr = d.color_space == peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
    // 200 nits when Windows won't say: about where it puts SDR content by default.
    let sdr_white = if hdr {
        sdr_white_level_into(&d.device_name, scratch).unwrap_or(2.5)
    } else {
        1.0
    };
    let refresh_hz = refresh_hz_of(&d.device_name).unwrap_or(60);
    Display {
        hdr,
        sdr_white,
        refresh_hz,
    }
}

/// Active refresh rate (Hz) of the Windows display `device` (`\\.\DISPLAY1`).
fn refresh_hz_of(device: &[u16; 32]) -> Option<u32> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };
    // SAFETY: `DEVMODEW` is a plain-old-data Win32 struct where all-zero is valid.
    let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
    dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: `device` is a NUL-terminated UTF-16 display name and `dm.dmSize` is set.
    if unsafe { EnumDisplaySettingsW(device.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } != 0
        && dm.dmDisplayFrequency > 1
    {
        Some(dm.dmDisplayFrequency.clamp(24, 500))
    } else {
        None
    }
}

/// Windows' SDR white level on the display `device` (`\\.\DISPLAY1`), in scRGB.
#[expect(dead_code, reason = "thin wrapper around sdr_white_level_into")]
pub(super) fn sdr_white_level(device: &[u16; 32]) -> Option<f32> {
    let mut scratch = DisplayProbeScratch::default();
    sdr_white_level_into(device, &mut scratch)
}

/// Windows' SDR white level on `device` (`\\.\DISPLAY1`), reusing `scratch` buffers.
pub(super) fn sdr_white_level_into(
    device: &[u16; 32],
    scratch: &mut DisplayProbeScratch,
) -> Option<f32> {
    use windows_sys::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    let (mut np, mut nm) = (0u32, 0u32);
    // SAFETY: Out-pointers reference initialized stack locals.
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) } != 0 {
        return None;
    }
    scratch.paths.clear();
    // SAFETY: `DISPLAYCONFIG_PATH_INFO` is a POD struct where all-zero is valid.
    scratch
        .paths
        .resize(np as usize, unsafe { std::mem::zeroed() });
    scratch.modes.clear();
    // SAFETY: `DISPLAYCONFIG_MODE_INFO` is a POD struct where all-zero is valid.
    scratch
        .modes
        .resize(nm as usize, unsafe { std::mem::zeroed() });
    // SAFETY: `scratch.paths` and `scratch.modes` are sized according to `np` and `nm`.
    if unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            scratch.paths.as_mut_ptr(),
            &mut nm,
            scratch.modes.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } != 0
    {
        return None;
    }
    fn name(n: &[u16]) -> &[u16] {
        n.split(|&c| c == 0).next().unwrap_or(n)
    }
    let want = name(device);
    for p in scratch.paths.iter().take(np as usize) {
        // SAFETY: `DISPLAYCONFIG_SOURCE_DEVICE_NAME` is a POD struct where all-zero is valid.
        let mut source: DISPLAYCONFIG_SOURCE_DEVICE_NAME = unsafe { std::mem::zeroed() };
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source.header.adapterId = p.sourceInfo.adapterId;
        source.header.id = p.sourceInfo.id;
        // SAFETY: `source.header` is initialized with the matching struct type and size.
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0
            || name(&source.viewGdiDeviceName) != want
        {
            continue;
        }
        // SAFETY: `DISPLAYCONFIG_SDR_WHITE_LEVEL` is a POD struct where all-zero is valid.
        let mut white: DISPLAYCONFIG_SDR_WHITE_LEVEL = unsafe { std::mem::zeroed() };
        white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
        white.header.size = std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
        white.header.adapterId = p.targetInfo.adapterId;
        white.header.id = p.targetInfo.id;
        // SDRWhiteLevel: 1000 is 80 nits.
        // SAFETY: `white.header` is initialized with the matching struct type and size.
        if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 && white.SDRWhiteLevel > 0
        {
            return Some(white.SDRWhiteLevel as f32 / 1000.0);
        }
    }
    None
}

pub(super) fn monitor_of(hwnd: HWND) -> usize {
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    // SAFETY: `MonitorFromWindow` safely handles any HWND (returning nearest monitor or null).
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) as usize }
}

pub(super) fn factory() -> Option<ComPtr<IDXGIFactory1>> {
    type Create = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` from `dxgi.dll` in System32 matches the `Create` signature.
    let create: Create =
        unsafe { std::mem::transmute(system_proc("dxgi.dll", c"CreateDXGIFactory1")?) };
    let mut f = 0usize;
    // SAFETY: `IID` is valid and `f` is an initialized stack local.
    if unsafe { create(&IDXGIFactory1::IID, &mut f) } < 0 {
        return None;
    }
    // SAFETY: On success `CreateDXGIFactory1` returns an owned `IDXGIFactory1` pointer.
    unsafe { ComPtr::from_raw(f) }
}

/// The first adapter's (where frames read back as pixels are drawn).
pub(super) fn default_luid() -> Option<Luid> {
    let f = factory()?;
    let adapter = f.enum_adapters1(0)?;
    adapter.desc1_luid()
}

/// The adapter a shared texture lives on.
pub(super) fn luid_of(handle: HANDLE) -> Option<Luid> {
    if handle.is_null() {
        return None;
    }
    let f = factory()?;
    let f2 = f.query::<IDXGIFactory2>()?;
    f2.get_shared_resource_adapter_luid(handle)
}
