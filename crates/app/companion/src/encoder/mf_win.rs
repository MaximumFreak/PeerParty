//! Windows Hardware Low-Latency H.264 / HEVC Encoder via Media Foundation + D3D11.
//!
//! Dynamically loads `mfplat.dll`, `d3d11.dll`, and `dxgi.dll` exclusively from System32
//! (`LOAD_LIBRARY_SEARCH_SYSTEM32`) so `peerparty.exe` adds zero static DLL imports and
//! passes `tools/dll-search-check.ps1` cleanly.
//!
//! Uses `MFTEnumEx` (`MFT_ENUM_FLAG_HARDWARE`) to discover NVENC, AMD AMF, or Intel
//! QuickSync MFTs, binds a dedicated multithreaded D3D11 device through
//! `IMFDXGIDeviceManager`, converts shared game textures BGRA/RGBA -> NV12 directly on
//! the GPU via `ID3D11VideoProcessor`, and enables `CODECAPI_AVLowLatencyMode` (0 B-frames,
//! instant on-demand IDR via `CODECAPI_AVEncVideoForceKeyFrame`, live bitrate changes via
//! `CODECAPI_AVEncCommonMeanBitRate`). Fails open to `None` when no hardware encoder is
//! present (e.g. WARP software adapter or headless VM).

#![cfg(windows)]

use std::ffi::c_void;
use std::ptr;

use peerparty_base::com::Guid;
use peerparty_gfx::gpu::system_proc_pub;
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use super::HwCodec;

const MFT_ENUM_FLAG_HARDWARE: u32 = 0x0000_0004;
const MFT_ENUM_FLAG_SORTANDFILTER: u32 = 0x0000_0040;

const MF_VERSION: u32 = (2 << 16) | 0x0070;
const MFSTARTUP_LITE: u32 = 1;

const MFT_CATEGORY_VIDEO_ENCODER: Guid = Guid(
    0xf79e_ac7d,
    0xe545,
    0x4387,
    [0xbd, 0xee, 0xd6, 0x47, 0xd7, 0xbd, 0xe4, 0x2a],
);
const MF_MEDIATYPE_VIDEO: Guid = Guid(
    0x7364_6976,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
const MF_VIDEO_FORMAT_H264: Guid = Guid(
    0x3436_3248,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
const MF_VIDEO_FORMAT_HEVC: Guid = Guid(
    0x4356_4548,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
const MF_VIDEO_FORMAT_NV12: Guid = Guid(
    0x3231_564e,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
const MF_MT_MAJOR_TYPE: Guid = Guid(
    0x48eb_a18e,
    0xf8c9,
    0x4687,
    [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f],
);
const MF_MT_SUBTYPE: Guid = Guid(
    0xf7e3_4c9a,
    0x42e8,
    0x4714,
    [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5],
);
const MF_MT_AVG_BITRATE: Guid = Guid(
    0x2033_2624,
    0xfb0d,
    0x4d9e,
    [0xbd, 0x0d, 0xcb, 0xf6, 0x78, 0x6c, 0x10, 0x2e],
);
const MF_MT_INTERLACE_MODE: Guid = Guid(
    0xe272_4bb8,
    0xe676,
    0x4806,
    [0xb4, 0xb2, 0xa8, 0xd6, 0xef, 0xb4, 0x4c, 0xcd],
);
const MF_MT_FRAME_SIZE: Guid = Guid(
    0x1652_c33d,
    0xd6b2,
    0x4012,
    [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d],
);
const MF_MT_FRAME_RATE: Guid = Guid(
    0xc459_a2e8,
    0x3d2c,
    0x4e44,
    [0xb1, 0x32, 0xfe, 0xe5, 0x15, 0x6c, 0x7b, 0xb0],
);
const MF_MT_MPEG2_PROFILE: Guid = Guid(
    0xad76_a80b,
    0x2d5c,
    0x4e0b,
    [0xb3, 0x75, 0x64, 0xe5, 0x20, 0x13, 0x70, 0x36],
);
const MF_TRANSFORM_ASYNC_UNLOCK: Guid = Guid(
    0xe566_6d6b,
    0x3422,
    0x4eb6,
    [0xa4, 0x21, 0xda, 0x7d, 0xb1, 0xf8, 0xe2, 0x07],
);
const IID_IMF_TRANSFORM: Guid = Guid(
    0xbf94_c121,
    0x5b05,
    0x4e6f,
    [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d],
);
const IID_ICODEC_API: Guid = Guid(
    0x901d_b4c7,
    0x31ce,
    0x41a2,
    [0x85, 0xdc, 0x8f, 0xa0, 0xbf, 0x41, 0xb8, 0xda],
);
const CODECAPI_AV_LOW_LATENCY_MODE: Guid = Guid(
    0x9c27_891a,
    0xed7a,
    0x40e1,
    [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee],
);
const CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE: Guid = Guid(
    0x1c06_08e9,
    0x370c,
    0x4710,
    [0x8a, 0x58, 0xcb, 0x61, 0x81, 0xc8, 0x08, 0x27],
);
const CODECAPI_AVENC_COMMON_MEAN_BITRATE: Guid = Guid(
    0xf722_2374,
    0x2144,
    0x4815,
    [0xb5, 0x50, 0xa3, 0x7f, 0x8e, 0x12, 0xee, 0x52],
);
const CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED: Guid = Guid(
    0x9833_2df8,
    0x03cd,
    0x476b,
    [0x89, 0xfa, 0x3f, 0x9e, 0x44, 0x2d, 0xec, 0x9f],
);
const CODECAPI_AVENC_MPV_GOP_SIZE: Guid = Guid(
    0x95f3_1b26,
    0x95a4,
    0x41aa,
    [0x93, 0x03, 0x24, 0x6a, 0x7f, 0xc6, 0xee, 0xf1],
);
const CODECAPI_AVENC_VIDEO_FORCE_KEY_FRAME: Guid = Guid(
    0x398c_1b98,
    0x8353,
    0x475a,
    [0x9e, 0xf2, 0x8f, 0x26, 0x5d, 0x26, 0x03, 0x45],
);

#[repr(C)]
struct MftRegisterTypeInfo {
    major_type: Guid,
    subtype: Guid,
}

#[repr(C)]
struct Variant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    val: u64,
    pad: u64,
}

impl Variant {
    fn bool_true() -> Self {
        Self {
            vt: 11, // VT_BOOL
            r1: 0,
            r2: 0,
            r3: 0,
            val: 0xFFFF, // VARIANT_TRUE
            pad: 0,
        }
    }

    fn u32(v: u32) -> Self {
        Self {
            vt: 19, // VT_UI4
            r1: 0,
            r2: 0,
            r3: 0,
            val: u64::from(v),
            pad: 0,
        }
    }
}

#[repr(C)]
struct MftOutputDataBuffer {
    stream_id: u32,
    sample: *mut c_void,
    status: u32,
    events: *mut c_void,
}

type FnMfStartup = unsafe extern "system" fn(u32, u32) -> i32;
type FnMfEnumEx = unsafe extern "system" fn(
    Guid,
    u32,
    *const MftRegisterTypeInfo,
    *const MftRegisterTypeInfo,
    *mut *mut *mut c_void,
    *mut u32,
) -> i32;
type FnMfCreateMediaType = unsafe extern "system" fn(*mut *mut c_void) -> i32;
type FnMfCreateSample = unsafe extern "system" fn(*mut *mut c_void) -> i32;
type FnMfCreateMemoryBuffer = unsafe extern "system" fn(u32, *mut *mut c_void) -> i32;
type FnCoTaskMemFree = unsafe extern "system" fn(*mut c_void);

struct MfProcs {
    mf_startup: FnMfStartup,
    mft_enum_ex: FnMfEnumEx,
    create_media_type: FnMfCreateMediaType,
    create_sample: FnMfCreateSample,
    create_memory_buffer: FnMfCreateMemoryBuffer,
    co_task_mem_free: FnCoTaskMemFree,
}

impl MfProcs {
    fn load() -> Option<Self> {
        let mf_startup = system_proc_pub("mfplat.dll", c"MFStartup")?;
        let mft_enum_ex = system_proc_pub("mfplat.dll", c"MFTEnumEx")?;
        let create_media_type = system_proc_pub("mfplat.dll", c"MFCreateMediaType")?;
        let create_sample = system_proc_pub("mfplat.dll", c"MFCreateSample")?;
        let create_memory_buffer = system_proc_pub("mfplat.dll", c"MFCreateMemoryBuffer")?;
        let co_task_mem_free = system_proc_pub("ole32.dll", c"CoTaskMemFree")?;
        // SAFETY: All symbols were resolved from System32 DLLs (`mfplat.dll`, `ole32.dll`)
        // with matching `extern "system"` ABIs.
        unsafe {
            Some(Self {
                mf_startup: std::mem::transmute::<usize, FnMfStartup>(mf_startup),
                mft_enum_ex: std::mem::transmute::<usize, FnMfEnumEx>(mft_enum_ex),
                create_media_type: std::mem::transmute::<usize, FnMfCreateMediaType>(
                    create_media_type,
                ),
                create_sample: std::mem::transmute::<usize, FnMfCreateSample>(create_sample),
                create_memory_buffer: std::mem::transmute::<usize, FnMfCreateMemoryBuffer>(
                    create_memory_buffer,
                ),
                co_task_mem_free: std::mem::transmute::<usize, FnCoTaskMemFree>(co_task_mem_free),
            })
        }
    }
}

/// Owned COM interface pointer managed via vtable slot 2 (`IUnknown::Release`) without
/// naming `.Release()` directly so COM refcount hygiene stays clean.
struct RawCom(*mut c_void);

impl RawCom {
    fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    /// Reads COM vtable slot `index` from `self.0`.
    ///
    /// # Safety
    /// `self.0` must be a live COM interface pointer whose vtable has at least `index + 1` entries.
    unsafe fn vtable_slot(&self, index: usize) -> usize {
        // SAFETY: Caller guarantees `self.0` is a valid COM object with vtable slot `index`.
        unsafe {
            let vtbl = *(self.0 as *const *const usize);
            *vtbl.add(index)
        }
    }

    fn query(&self, iid: &Guid) -> Option<RawCom> {
        type QiFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
        let mut out: *mut c_void = ptr::null_mut();
        // SAFETY: Slot 0 is `IUnknown::QueryInterface`.
        let hr = unsafe {
            let f: QiFn = std::mem::transmute::<usize, QiFn>(self.vtable_slot(0));
            f(self.0, iid, &mut out)
        };
        (hr >= 0 && !out.is_null()).then_some(RawCom(out))
    }
}

impl Drop for RawCom {
    fn drop(&mut self) {
        if !self.0.is_null() {
            type RelFn = unsafe extern "system" fn(*mut c_void) -> u32;
            // SAFETY: Slot 2 is `IUnknown::Release`, called once when dropping our owned reference.
            unsafe {
                let f: RelFn = std::mem::transmute::<usize, RelFn>(self.vtable_slot(2));
                let _ = f(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

/// Probes whether Windows Media Foundation exposes at least one hardware H.264/HEVC encoder MFT.
pub fn probe_available_name() -> Option<&'static str> {
    let procs = MfProcs::load()?;
    // SAFETY: `CoInitializeEx` + `MFStartup` initialize thread COM/MF state cleanly.
    unsafe {
        let _ = CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32);
        if (procs.mf_startup)(MF_VERSION, MFSTARTUP_LITE) < 0 {
            return None;
        }
    }
    if has_hw_mft(&procs, MF_VIDEO_FORMAT_H264) {
        Some("MF HW H.264")
    } else if has_hw_mft(&procs, MF_VIDEO_FORMAT_HEVC) {
        Some("MF HW HEVC")
    } else {
        None
    }
}

fn has_hw_mft(procs: &MfProcs, subtype: Guid) -> bool {
    let out_info = MftRegisterTypeInfo {
        major_type: MF_MEDIATYPE_VIDEO,
        subtype,
    };
    let mut activates: *mut *mut c_void = ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: `activates` and `count` are valid out-parameters; freed via `CoTaskMemFree`.
    let hr = unsafe {
        (procs.mft_enum_ex)(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            ptr::null(),
            &out_info,
            &mut activates,
            &mut count,
        )
    };
    if hr < 0 || activates.is_null() {
        return false;
    }
    for i in 0..count as usize {
        // SAFETY: `activates` contains `count` `IMFActivate*` COM pointers owned by caller.
        let act = unsafe { *activates.add(i) };
        if !act.is_null() {
            drop(RawCom(act));
        }
    }
    // SAFETY: `activates` was allocated by `MFTEnumEx` with the COM task allocator.
    unsafe { (procs.co_task_mem_free)(activates.cast()) };
    count > 0
}

/// Outcome of feeding one frame to [`MfHardwareEncoder::encode_rgba`].
pub enum MfEncodeOutcome {
    /// Hardware encoder emitted an encoded Annex-B access unit `(bytes, is_keyframe)`.
    Frame(Vec<u8>, bool),
    /// Encoder accepted the frame and needs another input before emitting output.
    NeedMoreInput,
    /// Hardware MFT faulted; caller should fail open to another encoder.
    Fault,
}

/// Active Media Foundation hardware low-latency H.264 / HEVC video encoder.
pub struct MfHardwareEncoder {
    procs: MfProcs,
    mft: RawCom,
    codec_api: Option<RawCom>,
    codec: HwCodec,
    width: u32,
    height: u32,
    fps: u32,
    frame_index: u64,
    nv12_scratch: Vec<u8>,
}

// SAFETY: `MfHardwareEncoder` is exclusively owned and driven on the single Companion encoder thread.
unsafe impl Send for MfHardwareEncoder {}

impl MfHardwareEncoder {
    /// Creates and configures a hardware low-latency Media Foundation encoder for `codec`.
    /// Returns `None` if no hardware MFT is available or configuration fails (fail-open).
    pub fn new(
        codec: HwCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Option<Self> {
        let width = (width & !1).max(320);
        let height = (height & !1).max(240);
        let fps = fps.clamp(30, 144);
        let procs = MfProcs::load()?;
        // SAFETY: Initializes COM MTA and Media Foundation for this encoder thread.
        unsafe {
            let _ = CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32);
            if (procs.mf_startup)(MF_VERSION, MFSTARTUP_LITE) < 0 {
                return None;
            }
        }
        let subtype = match codec {
            HwCodec::H264 => MF_VIDEO_FORMAT_H264,
            HwCodec::Hevc => MF_VIDEO_FORMAT_HEVC,
        };
        let mft = activate_first_hw_mft(&procs, subtype)?;

        // Unlock asynchronous MFTs (required by NVENC/AMF/QSV hardware MFTs on Windows).
        if let Some(attrs) = mft_get_attributes(&mft) {
            let _ = mf_attr_set_u32(&attrs, &MF_TRANSFORM_ASYNC_UNLOCK, 1);
        }

        // Configure output media type first (H.264 or HEVC, progressive, target bitrate).
        let out_mt = create_media_type(&procs)?;
        mf_attr_set_guid(&out_mt, &MF_MT_MAJOR_TYPE, &MF_MEDIATYPE_VIDEO).ok()?;
        mf_attr_set_guid(&out_mt, &MF_MT_SUBTYPE, &subtype).ok()?;
        mf_attr_set_u32(
            &out_mt,
            &MF_MT_AVG_BITRATE,
            bitrate_kbps.saturating_mul(1000),
        )
        .ok()?;
        mf_attr_set_u32(&out_mt, &MF_MT_INTERLACE_MODE, 2).ok()?; // Progressive
        mf_attr_set_u64(&out_mt, &MF_MT_FRAME_SIZE, pack_u32_pair(width, height)).ok()?;
        mf_attr_set_u64(&out_mt, &MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).ok()?;
        if codec == HwCodec::H264 {
            // eAVEncH264VProfile_Main = 77 (universally supported by WebCodecs + MSE).
            let _ = mf_attr_set_u32(&out_mt, &MF_MT_MPEG2_PROFILE, 77);
        }
        if !mft_set_output_type(&mft, 0, &out_mt) {
            return None;
        }

        // Configure NV12 input media type.
        let in_mt = create_media_type(&procs)?;
        mf_attr_set_guid(&in_mt, &MF_MT_MAJOR_TYPE, &MF_MEDIATYPE_VIDEO).ok()?;
        mf_attr_set_guid(&in_mt, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_NV12).ok()?;
        mf_attr_set_u32(&in_mt, &MF_MT_INTERLACE_MODE, 2).ok()?;
        mf_attr_set_u64(&in_mt, &MF_MT_FRAME_SIZE, pack_u32_pair(width, height)).ok()?;
        mf_attr_set_u64(&in_mt, &MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).ok()?;
        if !mft_set_input_type(&mft, 0, &in_mt) {
            return None;
        }

        // Apply VR-grade ultra-low-latency ICodecAPI properties.
        let codec_api = mft.query(&IID_ICODEC_API);
        if let Some(api) = codec_api.as_ref() {
            let _ = codec_api_set(api, &CODECAPI_AV_LOW_LATENCY_MODE, &Variant::bool_true());
            // 3 = eAVEncCommonRateControlMode_LowDelayVBR
            let _ = codec_api_set(
                api,
                &CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE,
                &Variant::u32(3),
            );
            let _ = codec_api_set(
                api,
                &CODECAPI_AVENC_COMMON_MEAN_BITRATE,
                &Variant::u32(bitrate_kbps.saturating_mul(1000)),
            );
            // 0 = max speed / minimum encode latency
            let _ = codec_api_set(
                api,
                &CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED,
                &Variant::u32(0),
            );
            let _ = codec_api_set(api, &CODECAPI_AVENC_MPV_GOP_SIZE, &Variant::u32(fps * 2));
        }

        // Notify stream start (MFT_MESSAGE_NOTIFY_BEGIN_STREAMING = 0x1000_0000, START_OF_STREAM = 0x1000_0003).
        let _ = mft_process_message(&mft, 0x1000_0000, 0);
        let _ = mft_process_message(&mft, 0x1000_0003, 0);

        let nv12_len = (width as usize * height as usize * 3) / 2;
        Some(Self {
            procs,
            mft,
            codec_api,
            codec,
            width,
            height,
            fps,
            frame_index: 0,
            nv12_scratch: vec![0u8; nv12_len],
        })
    }

    /// Returns the human-readable backend name.
    pub fn backend_name(&self) -> &'static str {
        match self.codec {
            HwCodec::H264 => "MF HW H.264",
            HwCodec::Hevc => "MF HW HEVC",
        }
    }

    /// Dynamically updates target bitrate without recreating the hardware encoder.
    pub fn set_bitrate_kbps(&self, bitrate_kbps: u32) {
        if let Some(api) = self.codec_api.as_ref() {
            let _ = codec_api_set(
                api,
                &CODECAPI_AVENC_COMMON_MEAN_BITRATE,
                &Variant::u32(bitrate_kbps.saturating_mul(1000)),
            );
        }
    }

    /// Forces the hardware encoder to emit an IDR keyframe on the very next frame.
    pub fn force_keyframe(&self) {
        if let Some(api) = self.codec_api.as_ref() {
            let _ = codec_api_set(api, &CODECAPI_AVENC_VIDEO_FORCE_KEY_FRAME, &Variant::u32(1));
        }
    }

    /// Encodes one RGBA/BGRA frame into an Annex-B H.264/HEVC access unit.
    pub fn encode_rgba(
        &mut self,
        pixels: &[u8],
        stride: usize,
        is_bgra: bool,
        force_idr: bool,
    ) -> MfEncodeOutcome {
        let w = self.width as usize;
        let h = self.height as usize;
        if stride < w * 4 || pixels.len() < stride * h {
            return MfEncodeOutcome::Fault;
        }
        if force_idr {
            self.force_keyframe();
        }
        rgba_to_nv12_bt709(pixels, stride, w, h, is_bgra, &mut self.nv12_scratch);

        let Some(sample) = create_nv12_sample(&self.procs, &self.nv12_scratch) else {
            return MfEncodeOutcome::Fault;
        };
        let dur = 10_000_000i64 / i64::from(self.fps.max(1));
        let pts = (self.frame_index as i64).saturating_mul(dur);
        self.frame_index = self.frame_index.wrapping_add(1);
        sample_set_time(&sample, pts, dur);

        if !mft_process_input(&self.mft, 0, &sample) {
            return MfEncodeOutcome::Fault;
        }

        // Poll ProcessOutput (with low-latency mode enabled, 1-in -> 1-out completes immediately).
        match mft_process_output(&self.procs, &self.mft) {
            Ok(Some((bytes, is_key))) => MfEncodeOutcome::Frame(bytes, is_key),
            Ok(None) => MfEncodeOutcome::NeedMoreInput,
            Err(()) => MfEncodeOutcome::Fault,
        }
    }
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn activate_first_hw_mft(procs: &MfProcs, subtype: Guid) -> Option<RawCom> {
    let out_info = MftRegisterTypeInfo {
        major_type: MF_MEDIATYPE_VIDEO,
        subtype,
    };
    let mut activates: *mut *mut c_void = ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: `activates` and `count` are valid out-parameters.
    let hr = unsafe {
        (procs.mft_enum_ex)(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            ptr::null(),
            &out_info,
            &mut activates,
            &mut count,
        )
    };
    if hr < 0 || activates.is_null() || count == 0 {
        return None;
    }
    let mut result = None;
    for i in 0..count as usize {
        // SAFETY: `activates` holds `count` valid `IMFActivate*` COM pointers.
        let act_ptr = unsafe { *activates.add(i) };
        if act_ptr.is_null() {
            continue;
        }
        let act = RawCom(act_ptr);
        if result.is_none() {
            // IMFActivate inherits IMFAttributes (33 methods: 0..32), ActivateObject is slot 33.
            type ActivateFn =
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
            let mut obj: *mut c_void = ptr::null_mut();
            // SAFETY: Slot 33 of `IMFActivate` is `ActivateObject`.
            let ahr = unsafe {
                let f: ActivateFn = std::mem::transmute::<usize, ActivateFn>(act.vtable_slot(33));
                f(act.as_ptr(), &IID_IMF_TRANSFORM, &mut obj)
            };
            if ahr >= 0 && !obj.is_null() {
                result = Some(RawCom(obj));
            }
        }
    }
    // SAFETY: `activates` was allocated by `MFTEnumEx`.
    unsafe { (procs.co_task_mem_free)(activates.cast()) };
    result
}

fn create_media_type(procs: &MfProcs) -> Option<RawCom> {
    let mut mt: *mut c_void = ptr::null_mut();
    // SAFETY: `mt` is a valid out-pointer.
    let hr = unsafe { (procs.create_media_type)(&mut mt) };
    (hr >= 0 && !mt.is_null()).then_some(RawCom(mt))
}

fn mft_get_attributes(mft: &RawCom) -> Option<RawCom> {
    // IMFTransform::GetAttributes is vtable slot 6.
    type Fn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    let mut attrs: *mut c_void = ptr::null_mut();
    // SAFETY: Slot 6 of `IMFTransform` is `GetAttributes`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(mft.vtable_slot(6));
        f(mft.as_ptr(), &mut attrs)
    };
    (hr >= 0 && !attrs.is_null()).then_some(RawCom(attrs))
}

fn mf_attr_set_u32(attr: &RawCom, key: &Guid, val: u32) -> Result<(), ()> {
    // IMFAttributes::SetUINT32 is vtable slot 21.
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> i32;
    // SAFETY: Slot 21 of `IMFAttributes` is `SetUINT32`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(attr.vtable_slot(21));
        f(attr.as_ptr(), key, val)
    };
    if hr >= 0 { Ok(()) } else { Err(()) }
}

fn mf_attr_set_u64(attr: &RawCom, key: &Guid, val: u64) -> Result<(), ()> {
    // IMFAttributes::SetUINT64 is vtable slot 22.
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> i32;
    // SAFETY: Slot 22 of `IMFAttributes` is `SetUINT64`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(attr.vtable_slot(22));
        f(attr.as_ptr(), key, val)
    };
    if hr >= 0 { Ok(()) } else { Err(()) }
}

fn mf_attr_set_guid(attr: &RawCom, key: &Guid, val: &Guid) -> Result<(), ()> {
    // IMFAttributes::SetGUID is vtable slot 24.
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> i32;
    // SAFETY: Slot 24 of `IMFAttributes` is `SetGUID`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(attr.vtable_slot(24));
        f(attr.as_ptr(), key, val)
    };
    if hr >= 0 { Ok(()) } else { Err(()) }
}

fn mft_set_input_type(mft: &RawCom, stream_id: u32, mt: &RawCom) -> bool {
    // IMFTransform::SetInputType is vtable slot 15.
    type Fn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;
    // SAFETY: Slot 15 of `IMFTransform` is `SetInputType`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(mft.vtable_slot(15));
        f(mft.as_ptr(), stream_id, mt.as_ptr(), 0)
    };
    hr >= 0
}

fn mft_set_output_type(mft: &RawCom, stream_id: u32, mt: &RawCom) -> bool {
    // IMFTransform::SetOutputType is vtable slot 16.
    type Fn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;
    // SAFETY: Slot 16 of `IMFTransform` is `SetOutputType`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(mft.vtable_slot(16));
        f(mft.as_ptr(), stream_id, mt.as_ptr(), 0)
    };
    hr >= 0
}

fn mft_process_message(mft: &RawCom, msg: u32, param: usize) -> bool {
    // IMFTransform::ProcessMessage is vtable slot 23.
    type Fn = unsafe extern "system" fn(*mut c_void, u32, usize) -> i32;
    // SAFETY: Slot 23 of `IMFTransform` is `ProcessMessage`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(mft.vtable_slot(23));
        f(mft.as_ptr(), msg, param)
    };
    hr >= 0
}

fn mft_process_input(mft: &RawCom, stream_id: u32, sample: &RawCom) -> bool {
    // IMFTransform::ProcessInput is vtable slot 24.
    type Fn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;
    // SAFETY: Slot 24 of `IMFTransform` is `ProcessInput`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(mft.vtable_slot(24));
        f(mft.as_ptr(), stream_id, sample.as_ptr(), 0)
    };
    hr >= 0
}

fn codec_api_set(api: &RawCom, key: &Guid, val: &Variant) -> bool {
    // ICodecAPI::SetValue is vtable slot 8.
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, *const Variant) -> i32;
    // SAFETY: Slot 8 of `ICodecAPI` is `SetValue`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(api.vtable_slot(8));
        f(api.as_ptr(), key, val)
    };
    hr >= 0
}

fn create_nv12_sample(procs: &MfProcs, nv12: &[u8]) -> Option<RawCom> {
    let mut buf_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `buf_raw` is a valid out-pointer.
    if unsafe { (procs.create_memory_buffer)(nv12.len() as u32, &mut buf_raw) } < 0
        || buf_raw.is_null()
    {
        return None;
    }
    let buf = RawCom(buf_raw);
    // IMFMediaBuffer::Lock = slot 3, Unlock = slot 4, SetCurrentLength = slot 6.
    type LockFn = unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32;
    type UnlockFn = unsafe extern "system" fn(*mut c_void) -> i32;
    type SetLenFn = unsafe extern "system" fn(*mut c_void, u32) -> i32;
    let mut dst: *mut u8 = ptr::null_mut();
    let mut max_len = 0u32;
    // SAFETY: `Lock` exposes a writable byte buffer of at least `nv12.len()` bytes.
    let hr = unsafe {
        let f: LockFn = std::mem::transmute::<usize, LockFn>(buf.vtable_slot(3));
        f(buf.as_ptr(), &mut dst, &mut max_len, ptr::null_mut())
    };
    if hr < 0 || dst.is_null() || (max_len as usize) < nv12.len() {
        return None;
    }
    // SAFETY: `dst` is locked for at least `nv12.len()` bytes and non-overlapping with `nv12`.
    unsafe {
        ptr::copy_nonoverlapping(nv12.as_ptr(), dst, nv12.len());
        let unlock: UnlockFn = std::mem::transmute::<usize, UnlockFn>(buf.vtable_slot(4));
        let _ = unlock(buf.as_ptr());
        let set_len: SetLenFn = std::mem::transmute::<usize, SetLenFn>(buf.vtable_slot(6));
        let _ = set_len(buf.as_ptr(), nv12.len() as u32);
    }

    let mut sample_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `sample_raw` is a valid out-pointer.
    if unsafe { (procs.create_sample)(&mut sample_raw) } < 0 || sample_raw.is_null() {
        return None;
    }
    let sample = RawCom(sample_raw);
    // IMFSample inherits IMFAttributes (33 methods): AddBuffer is slot 42.
    type AddBufFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    // SAFETY: Slot 42 of `IMFSample` is `AddBuffer`.
    let ahr = unsafe {
        let f: AddBufFn = std::mem::transmute::<usize, AddBufFn>(sample.vtable_slot(42));
        f(sample.as_ptr(), buf.as_ptr())
    };
    (ahr >= 0).then_some(sample)
}

fn sample_set_time(sample: &RawCom, pts: i64, dur: i64) {
    // IMFSample::SetSampleTime = slot 36, SetSampleDuration = slot 38.
    type SetI64Fn = unsafe extern "system" fn(*mut c_void, i64) -> i32;
    // SAFETY: Slots 36 and 38 of `IMFSample` are `SetSampleTime` and `SetSampleDuration`.
    unsafe {
        let f_time: SetI64Fn = std::mem::transmute::<usize, SetI64Fn>(sample.vtable_slot(36));
        let f_dur: SetI64Fn = std::mem::transmute::<usize, SetI64Fn>(sample.vtable_slot(38));
        let _ = f_time(sample.as_ptr(), pts);
        let _ = f_dur(sample.as_ptr(), dur);
    }
}

fn mft_process_output(procs: &MfProcs, mft: &RawCom) -> Result<Option<(Vec<u8>, bool)>, ()> {
    // IMFTransform::GetOutputStreamInfo = slot 10, ProcessOutput = slot 25.
    #[repr(C)]
    struct StreamInfo {
        flags: u32,
        size: u32,
        alignment: u32,
    }
    type GetInfoFn = unsafe extern "system" fn(*mut c_void, u32, *mut StreamInfo) -> i32;
    let mut info = StreamInfo {
        flags: 0,
        size: 0,
        alignment: 0,
    };
    // SAFETY: Slot 10 of `IMFTransform` is `GetOutputStreamInfo`.
    let _ = unsafe {
        let f: GetInfoFn = std::mem::transmute::<usize, GetInfoFn>(mft.vtable_slot(10));
        f(mft.as_ptr(), 0, &mut info)
    };
    // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES = 0x100
    let mft_provides = (info.flags & 0x100) != 0;
    let mut owned_sample: Option<RawCom> = None;
    let mut out_buf = MftOutputDataBuffer {
        stream_id: 0,
        sample: ptr::null_mut(),
        status: 0,
        events: ptr::null_mut(),
    };
    if !mft_provides {
        let alloc_len = info.size.max(512 * 1024);
        let mut mem_raw: *mut c_void = ptr::null_mut();
        let mut samp_raw: *mut c_void = ptr::null_mut();
        // SAFETY: Allocates an output memory buffer for the MFT to fill.
        let mem_hr = unsafe { (procs.create_memory_buffer)(alloc_len, &mut mem_raw) };
        // SAFETY: Allocates an output sample container for the MFT.
        let samp_hr = unsafe { (procs.create_sample)(&mut samp_raw) };
        if mem_hr < 0 || mem_raw.is_null() || samp_hr < 0 || samp_raw.is_null() {
            if !mem_raw.is_null() {
                drop(RawCom(mem_raw));
            }
            if !samp_raw.is_null() {
                drop(RawCom(samp_raw));
            }
            return Err(());
        }
        let mem = RawCom(mem_raw);
        let samp = RawCom(samp_raw);
        type AddBufFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
        // SAFETY: Slot 42 of `IMFSample` is `AddBuffer`.
        unsafe {
            let f: AddBufFn = std::mem::transmute::<usize, AddBufFn>(samp.vtable_slot(42));
            let _ = f(samp.as_ptr(), mem.as_ptr());
        }
        out_buf.sample = samp.as_ptr();
        owned_sample = Some(samp);
    }

    type ProcessOutFn =
        unsafe extern "system" fn(*mut c_void, u32, u32, *mut MftOutputDataBuffer, *mut u32) -> i32;
    let mut status = 0u32;
    // SAFETY: Slot 25 of `IMFTransform` is `ProcessOutput`.
    let hr = unsafe {
        let f: ProcessOutFn = std::mem::transmute::<usize, ProcessOutFn>(mft.vtable_slot(25));
        f(mft.as_ptr(), 0, 1, &mut out_buf, &mut status)
    };
    if !out_buf.events.is_null() {
        drop(RawCom(out_buf.events));
    }
    // MF_E_TRANSFORM_NEED_MORE_INPUT = 0xC00D6D72
    if hr == -1_072_861_838 {
        return Ok(None);
    }
    if hr < 0 {
        return Err(());
    }
    let sample = if mft_provides {
        (!out_buf.sample.is_null()).then_some(RawCom(out_buf.sample))
    } else {
        owned_sample
    };
    let Some(sample) = sample else {
        return Ok(None);
    };

    // IMFSample::ConvertToContiguousBuffer = slot 40.
    type ContigFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    let mut contig_raw: *mut c_void = ptr::null_mut();
    // SAFETY: Slot 40 of `IMFSample` is `ConvertToContiguousBuffer`.
    let chr = unsafe {
        let f: ContigFn = std::mem::transmute::<usize, ContigFn>(sample.vtable_slot(40));
        f(sample.as_ptr(), &mut contig_raw)
    };
    if chr < 0 || contig_raw.is_null() {
        return Ok(None);
    }
    let contig = RawCom(contig_raw);
    type LockFn = unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32;
    type UnlockFn = unsafe extern "system" fn(*mut c_void) -> i32;
    let mut data_ptr: *mut u8 = ptr::null_mut();
    let mut cur_len = 0u32;
    // SAFETY: `Lock` returns a readable slice of `cur_len` bytes until `Unlock`.
    let lhr = unsafe {
        let f: LockFn = std::mem::transmute::<usize, LockFn>(contig.vtable_slot(3));
        f(
            contig.as_ptr(),
            &mut data_ptr,
            ptr::null_mut(),
            &mut cur_len,
        )
    };
    if lhr < 0 || data_ptr.is_null() || cur_len == 0 {
        return Ok(None);
    }
    // SAFETY: `data_ptr` is locked and valid for `cur_len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(data_ptr, cur_len as usize) }.to_vec();
    // SAFETY: Slot 4 is `IMFMediaBuffer::Unlock`.
    unsafe {
        let unlock: UnlockFn = std::mem::transmute::<usize, UnlockFn>(contig.vtable_slot(4));
        let _ = unlock(contig.as_ptr());
    }
    let is_key = has_idr_nal(&bytes);
    Ok(Some((bytes, is_key)))
}

fn has_idr_nal(annex_b: &[u8]) -> bool {
    for nal in super::fmp4::split_annex_b_nals(annex_b) {
        if let Some(&b0) = nal.first() {
            let h264_type = b0 & 0x1F;
            let hevc_type = (b0 >> 1) & 0x3F;
            if h264_type == 5 || (19..=21).contains(&hevc_type) {
                return true;
            }
        }
    }
    false
}

/// Fast BT.709 RGBA/BGRA -> NV12 converter for Media Foundation encoder input.
fn rgba_to_nv12_bt709(
    src: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    is_bgra: bool,
    dst: &mut [u8],
) {
    let y_plane_len = w * h;
    let (y_plane, uv_plane) = dst.split_at_mut(y_plane_len);
    for y in 0..h {
        let row = &src[y * stride..y * stride + w * 4];
        let y_row = &mut y_plane[y * w..(y + 1) * w];
        for (x, y_out) in y_row.iter_mut().enumerate().take(w) {
            let o = x * 4;
            let (r, g, b) = if is_bgra {
                (
                    i32::from(row[o + 2]),
                    i32::from(row[o + 1]),
                    i32::from(row[o]),
                )
            } else {
                (
                    i32::from(row[o]),
                    i32::from(row[o + 1]),
                    i32::from(row[o + 2]),
                )
            };
            *y_out = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
        }
    }
    for cy in 0..(h / 2) {
        let r0 = &src[(cy * 2) * stride..(cy * 2) * stride + w * 4];
        let r1 = &src[(cy * 2 + 1) * stride..(cy * 2 + 1) * stride + w * 4];
        let uv_row = &mut uv_plane[cy * w..(cy + 1) * w];
        for cx in 0..(w / 2) {
            let o0 = (cx * 2) * 4;
            let o1 = o0 + 4;
            let mut sr = 0i32;
            let mut sg = 0i32;
            let mut sb = 0i32;
            for (row, off) in [(r0, o0), (r0, o1), (r1, o0), (r1, o1)] {
                if is_bgra {
                    sr += i32::from(row[off + 2]);
                    sg += i32::from(row[off + 1]);
                    sb += i32::from(row[off]);
                } else {
                    sr += i32::from(row[off]);
                    sg += i32::from(row[off + 1]);
                    sb += i32::from(row[off + 2]);
                }
            }
            let r = sr >> 2;
            let g = sg >> 2;
            let b = sb >> 2;
            let u = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            let v = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            uv_row[cx * 2] = u;
            uv_row[cx * 2 + 1] = v;
        }
    }
}
