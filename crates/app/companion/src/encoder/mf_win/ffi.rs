//! Windows Hardware Low-Latency H.264 / HEVC Encoder via Media Foundation.
//!
//! Dynamically loads `mfplat.dll` and `ole32.dll` exclusively from System32
//! (`LOAD_LIBRARY_SEARCH_SYSTEM32`) so `peerparty.exe` adds zero static DLL imports and
//! passes `tools/dll-search-check.ps1` cleanly.
//!
//! Uses `MFTEnumEx` (`MFT_ENUM_FLAG_HARDWARE`) to discover NVENC, AMD AMF, or Intel
//! QuickSync MFTs, supports both Asynchronous MFTs (`IMFMediaEventGenerator`:
//! `METransformNeedInput` / `METransformHaveOutput` + `MF_E_TRANSFORM_STREAM_CHANGE`)
//! and Synchronous MFTs, converts BGRA/RGBA -> BT.709 NV12, and configures
//! `CODECAPI_AVLowLatencyMode` (0 B-frames, LowDelayVBR, instant on-demand IDR via
//! `CODECAPI_AVEncVideoForceKeyFrame`, live bitrate updates via
//! `CODECAPI_AVEncCommonMeanBitRate`). Fails open to `None` when no hardware encoder is
//! present (e.g. WARP software adapter or headless VM).

#![cfg(windows)]

use std::ffi::c_void;
use std::ptr;

use peerparty_base::com::Guid;
use peerparty_gfx::gpu::system_proc_pub;
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use super::super::HwCodec;

pub(super) const MFT_ENUM_FLAG_HARDWARE: u32 = 0x0000_0004;
pub(super) const MFT_ENUM_FLAG_SORTANDFILTER: u32 = 0x0000_0040;

pub(super) const MF_VERSION: u32 = (2 << 16) | 0x0070;
pub(super) const MFSTARTUP_LITE: u32 = 1;

// Media Foundation event types & HRESULTs.
pub(super) const ME_ERROR: u32 = 1;
pub(super) const ME_TRANSFORM_NEED_INPUT: u32 = 601;
pub(super) const ME_TRANSFORM_HAVE_OUTPUT: u32 = 602;
pub(super) const MF_EVENT_FLAG_NO_WAIT: u32 = 1;
pub(super) const MF_E_NO_EVENTS_AVAILABLE: i32 = -1_072_875_808; // 0xC00D3E80
pub(super) const MF_E_TRANSFORM_STREAM_CHANGE: i32 = -1_072_861_855; // 0xC00D6D61
pub(super) const MF_E_TRANSFORM_NEED_MORE_INPUT: i32 = -1_072_861_838; // 0xC00D6D72

// Verified Windows SDK COM vtable indices (`mftransform.h`, `mfobjects.h`, `strmif.h`):
pub(super) const SLOT_IMFATTRIBUTES_GET_UINT32: usize = 7;
pub(super) const SLOT_IMFATTRIBUTES_SET_UINT32: usize = 21;
pub(super) const SLOT_IMFATTRIBUTES_SET_UINT64: usize = 22;
pub(super) const SLOT_IMFATTRIBUTES_SET_GUID: usize = 24;
pub(super) const SLOT_IMFACTIVATE_ACTIVATE_OBJECT: usize = 33;
pub(super) const SLOT_IMFTRANSFORM_GET_INPUT_STREAM_INFO: usize = 6;
pub(super) const SLOT_IMFTRANSFORM_GET_OUTPUT_STREAM_INFO: usize = 7;
pub(super) const SLOT_IMFTRANSFORM_GET_ATTRIBUTES: usize = 8;
pub(super) const SLOT_IMFTRANSFORM_GET_OUTPUT_AVAILABLE_TYPE: usize = 14;
pub(super) const SLOT_IMFTRANSFORM_SET_INPUT_TYPE: usize = 15;
pub(super) const SLOT_IMFTRANSFORM_SET_OUTPUT_TYPE: usize = 16;
pub(super) const SLOT_IMFTRANSFORM_PROCESS_MESSAGE: usize = 23;
pub(super) const SLOT_IMFTRANSFORM_PROCESS_INPUT: usize = 24;
pub(super) const SLOT_IMFTRANSFORM_PROCESS_OUTPUT: usize = 25;
pub(super) const SLOT_ICODECAPI_SET_VALUE: usize = 9;
pub(super) const SLOT_IMFSAMPLE_SET_SAMPLE_TIME: usize = 36;
pub(super) const SLOT_IMFSAMPLE_SET_SAMPLE_DURATION: usize = 38;
pub(super) const SLOT_IMFSAMPLE_CONVERT_TO_CONTIGUOUS_BUFFER: usize = 41;
pub(super) const SLOT_IMFSAMPLE_ADD_BUFFER: usize = 42;
pub(super) const SLOT_IMFMEDIABUFFER_LOCK: usize = 3;
pub(super) const SLOT_IMFMEDIABUFFER_UNLOCK: usize = 4;
pub(super) const SLOT_IMFMEDIABUFFER_SET_CURRENT_LENGTH: usize = 6;
pub(super) const SLOT_IMFEVENTGEN_GET_EVENT: usize = 3;
pub(super) const SLOT_IMFMEDIAEVENT_GET_TYPE: usize = 33;
pub(super) const SLOT_IMFSHUTDOWN_SHUTDOWN: usize = 3;

// Media Foundation transform message constants (`mftransform.h`).
pub(super) const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
pub(super) const MFT_MESSAGE_NOTIFY_END_STREAMING: u32 = 0x1000_0001;
pub(super) const MFT_MESSAGE_NOTIFY_END_OF_STREAM: u32 = 0x1000_0002;
pub(super) const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;

// Rate control modes (`codecapi.h` `eAVEncCommonRateControlMode`).
pub(super) const RATE_CONTROL_CBR: u32 = 0;
pub(super) const RATE_CONTROL_LOW_DELAY_VBR: u32 = 4;

// BT.709 limited-range video colorimetry (`mfobjects.h`).
pub(super) const MF_VIDEO_TRANSFER_MATRIX_BT709: u32 = 1;
pub(super) const MF_VIDEO_PRIMARIES_BT709: u32 = 2;
pub(super) const MF_VIDEO_TRANS_FUNC_709: u32 = 5;
pub(super) const MF_NOMINAL_RANGE_16_235: u32 = 2;

pub(super) const MFT_CATEGORY_VIDEO_ENCODER: Guid = Guid(
    0xf79e_ac7d,
    0xe545,
    0x4387,
    [0xbd, 0xee, 0xd6, 0x47, 0xd7, 0xbd, 0xe4, 0x2a],
);
pub(super) const MF_MEDIATYPE_VIDEO: Guid = Guid(
    0x7364_6976,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
pub(super) const MF_VIDEO_FORMAT_H264: Guid = Guid(
    0x3436_3248,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
pub(super) const MF_VIDEO_FORMAT_HEVC: Guid = Guid(
    0x4356_4548,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
pub(super) const MF_VIDEO_FORMAT_NV12: Guid = Guid(
    0x3231_564e,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
pub(super) const MF_MT_MAJOR_TYPE: Guid = Guid(
    0x48eb_a18e,
    0xf8c9,
    0x4687,
    [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f],
);
pub(super) const MF_MT_SUBTYPE: Guid = Guid(
    0xf7e3_4c9a,
    0x42e8,
    0x4714,
    [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5],
);
pub(super) const MF_MT_AVG_BITRATE: Guid = Guid(
    0x2033_2624,
    0xfb0d,
    0x4d9e,
    [0xbd, 0x0d, 0xcb, 0xf6, 0x78, 0x6c, 0x10, 0x2e],
);
pub(super) const MF_MT_INTERLACE_MODE: Guid = Guid(
    0xe272_4bb8,
    0xe676,
    0x4806,
    [0xb4, 0xb2, 0xa8, 0xd6, 0xef, 0xb4, 0x4c, 0xcd],
);
pub(super) const MF_MT_FRAME_SIZE: Guid = Guid(
    0x1652_c33d,
    0xd6b2,
    0x4012,
    [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d],
);
pub(super) const MF_MT_FRAME_RATE: Guid = Guid(
    0xc459_a2e8,
    0x3d2c,
    0x4e44,
    [0xb1, 0x32, 0xfe, 0xe5, 0x15, 0x6c, 0x7b, 0xb0],
);
pub(super) const MF_MT_MPEG2_PROFILE: Guid = Guid(
    0xad76_a80b,
    0x2d5c,
    0x4e0b,
    [0xb3, 0x75, 0x64, 0xe5, 0x20, 0x13, 0x70, 0x36],
);
pub(super) const MF_MT_TRANSFER_FUNCTION: Guid = Guid(
    0x5fb0_fce9,
    0xbe5c,
    0x4935,
    [0xa8, 0x11, 0xec, 0x83, 0x8f, 0x8e, 0xed, 0x93],
);
pub(super) const MF_MT_VIDEO_PRIMARIES: Guid = Guid(
    0xdbfb_e4d7,
    0x0740,
    0x4ee0,
    [0x81, 0x92, 0x85, 0x0a, 0xb0, 0xe2, 0x19, 0x35],
);
pub(super) const MF_MT_YUV_MATRIX: Guid = Guid(
    0x3e23_d450,
    0x2c75,
    0x4d25,
    [0xa0, 0x0e, 0xb9, 0x16, 0x70, 0xd1, 0x23, 0x27],
);
pub(super) const MF_MT_VIDEO_NOMINAL_RANGE: Guid = Guid(
    0xc21b_8ee5,
    0xb956,
    0x4071,
    [0x8d, 0xaf, 0x32, 0x5e, 0xdf, 0x5c, 0xab, 0x11],
);
pub(super) const MF_TRANSFORM_ASYNC: Guid = Guid(
    0xf81a_699a,
    0x649a,
    0x497d,
    [0x8c, 0x73, 0x29, 0xf8, 0xfe, 0xd6, 0xad, 0x7a],
);
pub(super) const MF_TRANSFORM_ASYNC_UNLOCK: Guid = Guid(
    0xe566_6d6b,
    0x3422,
    0x4eb6,
    [0xa4, 0x21, 0xda, 0x7d, 0xb1, 0xf8, 0xe2, 0x07],
);
pub(super) const IID_IMF_TRANSFORM: Guid = Guid(
    0xbf94_c121,
    0x5b05,
    0x4e6f,
    [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d],
);
pub(super) const IID_IMF_MEDIA_EVENT_GENERATOR: Guid = Guid(
    0x2cd0_bd52,
    0xbcd5,
    0x4b89,
    [0xb6, 0x2c, 0xea, 0xdc, 0x0c, 0x03, 0x1e, 0x7d],
);
pub(super) const IID_IMF_SHUTDOWN: Guid = Guid(
    0x97ec_2ea4,
    0x0e42,
    0x4937,
    [0x97, 0xac, 0x9d, 0x6d, 0x32, 0x88, 0x24, 0xe1],
);
pub(super) const IID_ICODEC_API: Guid = Guid(
    0x901d_b4c7,
    0x31ce,
    0x41a2,
    [0x85, 0xdc, 0x8f, 0xa0, 0xbf, 0x41, 0xb8, 0xda],
);
pub(super) const CODECAPI_AV_LOW_LATENCY_MODE: Guid = Guid(
    0x9c27_891a,
    0xed7a,
    0x40e1,
    [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee],
);
// Verified against Windows SDK `codecapi.h`:
// STATIC_CODECAPI_AVEncCommonRateControlMode = {1c0608e9-370c-4710-8a58-cb6181c42423}
pub(super) const CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE: Guid = Guid(
    0x1c06_08e9,
    0x370c,
    0x4710,
    [0x8a, 0x58, 0xcb, 0x61, 0x81, 0xc4, 0x24, 0x23],
);
pub(super) const CODECAPI_AVENC_COMMON_MEAN_BITRATE: Guid = Guid(
    0xf722_2374,
    0x2144,
    0x4815,
    [0xb5, 0x50, 0xa3, 0x7f, 0x8e, 0x12, 0xee, 0x52],
);
pub(super) const CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED: Guid = Guid(
    0x9833_2df8,
    0x03cd,
    0x476b,
    [0x89, 0xfa, 0x3f, 0x9e, 0x44, 0x2d, 0xec, 0x9f],
);
pub(super) const CODECAPI_AVENC_MPV_GOP_SIZE: Guid = Guid(
    0x95f3_1b26,
    0x95a4,
    0x41aa,
    [0x93, 0x03, 0x24, 0x6a, 0x7f, 0xc6, 0xee, 0xf1],
);
pub(super) const CODECAPI_AVENC_VIDEO_FORCE_KEY_FRAME: Guid = Guid(
    0x398c_1b98,
    0x8353,
    0x475a,
    [0x9e, 0xf2, 0x8f, 0x26, 0x5d, 0x26, 0x03, 0x45],
);

#[repr(C)]
pub(super) struct MftRegisterTypeInfo {
    pub(super) major_type: Guid,
    pub(super) subtype: Guid,
}

#[repr(C)]
pub(super) struct Variant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    val: u64,
    pad: u64,
}

impl Variant {
    pub(super) fn bool_true() -> Self {
        Self {
            vt: 11, // VT_BOOL
            r1: 0,
            r2: 0,
            r3: 0,
            val: 0xFFFF, // VARIANT_TRUE
            pad: 0,
        }
    }

    pub(super) fn u32(v: u32) -> Self {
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
pub(super) struct MftOutputDataBuffer {
    stream_id: u32,
    sample: *mut c_void,
    status: u32,
    events: *mut c_void,
}

type FnMfStartup = unsafe extern "system" fn(u32, u32) -> i32;
type FnMfShutdown = unsafe extern "system" fn() -> i32;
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
type FnCoUninitialize = unsafe extern "system" fn();

#[derive(Clone, Copy)]
pub(super) struct MfProcs {
    pub(super) mf_startup: FnMfStartup,
    pub(super) mf_shutdown: FnMfShutdown,
    pub(super) mft_enum_ex: FnMfEnumEx,
    pub(super) create_media_type: FnMfCreateMediaType,
    pub(super) create_sample: FnMfCreateSample,
    pub(super) create_memory_buffer: FnMfCreateMemoryBuffer,
    pub(super) co_task_mem_free: FnCoTaskMemFree,
    pub(super) co_uninitialize: FnCoUninitialize,
}

impl MfProcs {
    pub(super) fn load() -> Option<Self> {
        let mf_startup = system_proc_pub("mfplat.dll", c"MFStartup")?;
        let mf_shutdown = system_proc_pub("mfplat.dll", c"MFShutdown")?;
        let mft_enum_ex = system_proc_pub("mfplat.dll", c"MFTEnumEx")?;
        let create_media_type = system_proc_pub("mfplat.dll", c"MFCreateMediaType")?;
        let create_sample = system_proc_pub("mfplat.dll", c"MFCreateSample")?;
        let create_memory_buffer = system_proc_pub("mfplat.dll", c"MFCreateMemoryBuffer")?;
        let co_task_mem_free = system_proc_pub("ole32.dll", c"CoTaskMemFree")?;
        let co_uninitialize = system_proc_pub("ole32.dll", c"CoUninitialize")?;
        // SAFETY: All symbols were resolved from System32 DLLs (`mfplat.dll`, `ole32.dll`)
        // with matching `extern "system"` ABIs.
        unsafe {
            Some(Self {
                mf_startup: std::mem::transmute::<usize, FnMfStartup>(mf_startup),
                mf_shutdown: std::mem::transmute::<usize, FnMfShutdown>(mf_shutdown),
                mft_enum_ex: std::mem::transmute::<usize, FnMfEnumEx>(mft_enum_ex),
                create_media_type: std::mem::transmute::<usize, FnMfCreateMediaType>(
                    create_media_type,
                ),
                create_sample: std::mem::transmute::<usize, FnMfCreateSample>(create_sample),
                create_memory_buffer: std::mem::transmute::<usize, FnMfCreateMemoryBuffer>(
                    create_memory_buffer,
                ),
                co_task_mem_free: std::mem::transmute::<usize, FnCoTaskMemFree>(co_task_mem_free),
                co_uninitialize: std::mem::transmute::<usize, FnCoUninitialize>(co_uninitialize),
            })
        }
    }
}

/// RAII guard pairing `CoInitializeEx` + `MFStartup` with `MFShutdown` + `CoUninitialize`.
pub(super) struct MfSessionGuard {
    procs: MfProcs,
    com_inited: bool,
    mf_started: bool,
}

impl MfSessionGuard {
    pub(super) fn init(procs: MfProcs) -> Option<Self> {
        // SAFETY: Initializes COM MTA on the calling thread; only uninitialized if S_OK/S_FALSE.
        let co_hr = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) };
        let com_inited = co_hr == 0 || co_hr == 1;
        // SAFETY: Starts Media Foundation platform; paired with `MFShutdown` on drop.
        let mf_hr = unsafe { (procs.mf_startup)(MF_VERSION, MFSTARTUP_LITE) };
        if mf_hr < 0 {
            if com_inited {
                // SAFETY: Matches successful `CoInitializeEx` above on this thread.
                unsafe { (procs.co_uninitialize)() };
            }
            return None;
        }
        Some(Self {
            procs,
            com_inited,
            mf_started: true,
        })
    }
}

impl Drop for MfSessionGuard {
    fn drop(&mut self) {
        if self.mf_started {
            // SAFETY: Matches successful `MFStartup` in `init`.
            unsafe {
                let _ = (self.procs.mf_shutdown)();
            }
        }
        if self.com_inited {
            // SAFETY: Matches successful `CoInitializeEx` in `init` on this thread.
            unsafe { (self.procs.co_uninitialize)() };
        }
    }
}

/// Owned COM interface pointer managed via vtable slot 2 (`IUnknown::Release`).
pub(super) struct RawCom(pub(super) *mut c_void);

impl RawCom {
    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    /// Reads COM vtable slot `index` from `self.0`.
    ///
    /// # Safety
    /// `self.0` must be a live COM interface pointer whose vtable has at least `index + 1` entries.
    pub(super) unsafe fn vtable_slot(&self, index: usize) -> usize {
        // SAFETY: Caller guarantees `self.0` is a valid COM object with vtable slot `index`.
        unsafe {
            let vtbl = *(self.0 as *const *const usize);
            *vtbl.add(index)
        }
    }

    pub(super) fn query(&self, iid: &Guid) -> Option<RawCom> {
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

pub(super) fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

pub(super) fn activate_first_hw_mft(procs: &MfProcs, subtype: Guid) -> Option<RawCom> {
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
            type ActivateFn =
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
            let mut obj: *mut c_void = ptr::null_mut();
            // SAFETY: Slot 33 of `IMFActivate` is `ActivateObject`.
            let ahr = unsafe {
                let f: ActivateFn = std::mem::transmute::<usize, ActivateFn>(
                    act.vtable_slot(SLOT_IMFACTIVATE_ACTIVATE_OBJECT),
                );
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

pub(super) fn mft_shutdown(mft: &RawCom) {
    if let Some(sd) = mft.query(&IID_IMF_SHUTDOWN) {
        type ShutdownFn = unsafe extern "system" fn(*mut c_void) -> i32;
        // SAFETY: Slot 3 of `IMFShutdown` is `Shutdown`.
        unsafe {
            let f: ShutdownFn =
                std::mem::transmute::<usize, ShutdownFn>(sd.vtable_slot(SLOT_IMFSHUTDOWN_SHUTDOWN));
            let _ = f(sd.as_ptr());
        }
    }
}

pub(super) fn create_media_type(procs: &MfProcs) -> Option<RawCom> {
    let mut mt: *mut c_void = ptr::null_mut();
    // SAFETY: `mt` is a valid out-pointer.
    let hr = unsafe { (procs.create_media_type)(&mut mt) };
    (hr >= 0 && !mt.is_null()).then_some(RawCom(mt))
}

pub(super) fn mft_get_attributes(mft: &RawCom) -> Option<RawCom> {
    type Fn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    let mut attrs: *mut c_void = ptr::null_mut();
    // SAFETY: Slot 8 of `IMFTransform` is `GetAttributes`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(mft.vtable_slot(SLOT_IMFTRANSFORM_GET_ATTRIBUTES));
        f(mft.as_ptr(), &mut attrs)
    };
    (hr >= 0 && !attrs.is_null()).then_some(RawCom(attrs))
}

pub(super) fn mf_attr_get_u32(attr: &RawCom, key: &Guid) -> Option<u32> {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> i32;
    let mut val = 0u32;
    // SAFETY: Slot 7 of `IMFAttributes` is `GetUINT32`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(attr.vtable_slot(SLOT_IMFATTRIBUTES_GET_UINT32));
        f(attr.as_ptr(), key, &mut val)
    };
    (hr >= 0).then_some(val)
}

pub(super) fn mf_attr_set_u32(attr: &RawCom, key: &Guid, val: u32) -> Result<(), ()> {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> i32;
    // SAFETY: Slot 21 of `IMFAttributes` is `SetUINT32`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(attr.vtable_slot(SLOT_IMFATTRIBUTES_SET_UINT32));
        f(attr.as_ptr(), key, val)
    };
    if hr >= 0 { Ok(()) } else { Err(()) }
}

pub(super) fn mf_attr_set_u64(attr: &RawCom, key: &Guid, val: u64) -> Result<(), ()> {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> i32;
    // SAFETY: Slot 22 of `IMFAttributes` is `SetUINT64`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(attr.vtable_slot(SLOT_IMFATTRIBUTES_SET_UINT64));
        f(attr.as_ptr(), key, val)
    };
    if hr >= 0 { Ok(()) } else { Err(()) }
}

pub(super) fn mf_attr_set_guid(attr: &RawCom, key: &Guid, val: &Guid) -> Result<(), ()> {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> i32;
    // SAFETY: Slot 24 of `IMFAttributes` is `SetGUID`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(attr.vtable_slot(SLOT_IMFATTRIBUTES_SET_GUID));
        f(attr.as_ptr(), key, val)
    };
    if hr >= 0 { Ok(()) } else { Err(()) }
}

pub(super) fn mft_get_output_available_type(
    mft: &RawCom,
    stream_id: u32,
    index: u32,
) -> Option<RawCom> {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32;
    let mut mt: *mut c_void = ptr::null_mut();
    // SAFETY: Slot 14 of `IMFTransform` is `GetOutputAvailableType`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(
            mft.vtable_slot(SLOT_IMFTRANSFORM_GET_OUTPUT_AVAILABLE_TYPE),
        );
        f(mft.as_ptr(), stream_id, index, &mut mt)
    };
    (hr >= 0 && !mt.is_null()).then_some(RawCom(mt))
}

pub(super) fn mft_set_input_type(mft: &RawCom, stream_id: u32, mt: &RawCom) -> bool {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;
    // SAFETY: Slot 15 of `IMFTransform` is `SetInputType`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(mft.vtable_slot(SLOT_IMFTRANSFORM_SET_INPUT_TYPE));
        f(mft.as_ptr(), stream_id, mt.as_ptr(), 0)
    };
    hr >= 0
}

pub(super) fn mft_set_output_type(mft: &RawCom, stream_id: u32, mt: &RawCom) -> bool {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;
    // SAFETY: Slot 16 of `IMFTransform` is `SetOutputType`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(mft.vtable_slot(SLOT_IMFTRANSFORM_SET_OUTPUT_TYPE));
        f(mft.as_ptr(), stream_id, mt.as_ptr(), 0)
    };
    hr >= 0
}

pub(super) fn mft_process_message(mft: &RawCom, msg: u32, param: usize) -> bool {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, usize) -> i32;
    // SAFETY: Slot 23 of `IMFTransform` is `ProcessMessage`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(mft.vtable_slot(SLOT_IMFTRANSFORM_PROCESS_MESSAGE));
        f(mft.as_ptr(), msg, param)
    };
    hr >= 0
}

pub(super) fn mft_process_input(mft: &RawCom, stream_id: u32, sample: &RawCom) -> bool {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;
    // SAFETY: Slot 24 of `IMFTransform` is `ProcessInput`.
    let hr = unsafe {
        let f: Fn =
            std::mem::transmute::<usize, Fn>(mft.vtable_slot(SLOT_IMFTRANSFORM_PROCESS_INPUT));
        f(mft.as_ptr(), stream_id, sample.as_ptr(), 0)
    };
    hr >= 0
}

pub(super) fn codec_api_set(api: &RawCom, key: &Guid, val: &Variant) -> bool {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, *const Variant) -> i32;
    // SAFETY: Slot 9 of `ICodecAPI` is `SetValue`.
    let hr = unsafe {
        let f: Fn = std::mem::transmute::<usize, Fn>(api.vtable_slot(SLOT_ICODECAPI_SET_VALUE));
        f(api.as_ptr(), key, val)
    };
    hr >= 0
}

pub(super) fn event_gen_get_event(ev_gen: &RawCom, flags: u32) -> Result<Option<u32>, ()> {
    type GetEventFn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type GetTypeFn = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
    let mut ev_raw: *mut c_void = ptr::null_mut();
    // SAFETY: Slot 3 of `IMFMediaEventGenerator` is `GetEvent`.
    let hr = unsafe {
        let f: GetEventFn = std::mem::transmute::<usize, GetEventFn>(
            ev_gen.vtable_slot(SLOT_IMFEVENTGEN_GET_EVENT),
        );
        f(ev_gen.as_ptr(), flags, &mut ev_raw)
    };
    if hr == MF_E_NO_EVENTS_AVAILABLE {
        return Ok(None);
    }
    if hr < 0 || ev_raw.is_null() {
        return Err(());
    }
    let ev = RawCom(ev_raw);
    let mut met = 0u32;
    // SAFETY: Slot 33 of `IMFMediaEvent` is `GetType`.
    let type_hr = unsafe {
        let f: GetTypeFn =
            std::mem::transmute::<usize, GetTypeFn>(ev.vtable_slot(SLOT_IMFMEDIAEVENT_GET_TYPE));
        f(ev.as_ptr(), &mut met)
    };
    if type_hr < 0 { Err(()) } else { Ok(Some(met)) }
}

pub(super) fn alloc_sample_and_buffer(procs: &MfProcs, len: u32) -> Option<(RawCom, RawCom)> {
    let mut buf_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `buf_raw` is a valid out-pointer.
    if unsafe { (procs.create_memory_buffer)(len, &mut buf_raw) } < 0 || buf_raw.is_null() {
        return None;
    }
    let buf = RawCom(buf_raw);
    let mut sample_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `sample_raw` is a valid out-pointer.
    if unsafe { (procs.create_sample)(&mut sample_raw) } < 0 || sample_raw.is_null() {
        return None;
    }
    let sample = RawCom(sample_raw);
    type AddBufFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    // SAFETY: Slot 42 of `IMFSample` is `AddBuffer`.
    let ahr = unsafe {
        let f: AddBufFn =
            std::mem::transmute::<usize, AddBufFn>(sample.vtable_slot(SLOT_IMFSAMPLE_ADD_BUFFER));
        f(sample.as_ptr(), buf.as_ptr())
    };
    (ahr >= 0).then_some((sample, buf))
}

pub(super) fn fill_nv12_buffer(
    buf: &RawCom,
    nv12_len: usize,
    fill: impl FnOnce(&mut [u8]),
) -> bool {
    type LockFn = unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32;
    type UnlockFn = unsafe extern "system" fn(*mut c_void) -> i32;
    type SetLenFn = unsafe extern "system" fn(*mut c_void, u32) -> i32;
    let Ok(len_u32) = u32::try_from(nv12_len) else {
        return false;
    };
    let mut dst: *mut u8 = ptr::null_mut();
    let mut max_len = 0u32;
    // SAFETY: Slot 3 of `IMFMediaBuffer` is `Lock`.
    let hr = unsafe {
        let f: LockFn =
            std::mem::transmute::<usize, LockFn>(buf.vtable_slot(SLOT_IMFMEDIABUFFER_LOCK));
        f(buf.as_ptr(), &mut dst, &mut max_len, ptr::null_mut())
    };
    if hr < 0 || dst.is_null() || (max_len as usize) < nv12_len {
        if hr >= 0 {
            // SAFETY: Slot 4 of `IMFMediaBuffer` is `Unlock`, matching successful `Lock`.
            unsafe {
                let u: UnlockFn = std::mem::transmute::<usize, UnlockFn>(
                    buf.vtable_slot(SLOT_IMFMEDIABUFFER_UNLOCK),
                );
                let _ = u(buf.as_ptr());
            }
        }
        return false;
    }
    // SAFETY: `dst` is locked exclusively for at least `nv12_len` bytes.
    fill(unsafe { std::slice::from_raw_parts_mut(dst, nv12_len) });
    // SAFETY: Slots 4 and 6 of `IMFMediaBuffer` are `Unlock` and `SetCurrentLength`.
    let len_hr = unsafe {
        let u: UnlockFn =
            std::mem::transmute::<usize, UnlockFn>(buf.vtable_slot(SLOT_IMFMEDIABUFFER_UNLOCK));
        let _ = u(buf.as_ptr());
        let set_len: SetLenFn = std::mem::transmute::<usize, SetLenFn>(
            buf.vtable_slot(SLOT_IMFMEDIABUFFER_SET_CURRENT_LENGTH),
        );
        set_len(buf.as_ptr(), len_u32)
    };
    len_hr >= 0
}

pub(super) fn sample_set_time(sample: &RawCom, pts: i64, dur: i64) {
    type SetI64Fn = unsafe extern "system" fn(*mut c_void, i64) -> i32;
    // SAFETY: Slots 36 and 38 of `IMFSample` are `SetSampleTime` and `SetSampleDuration`.
    unsafe {
        let f_time: SetI64Fn = std::mem::transmute::<usize, SetI64Fn>(
            sample.vtable_slot(SLOT_IMFSAMPLE_SET_SAMPLE_TIME),
        );
        let f_dur: SetI64Fn = std::mem::transmute::<usize, SetI64Fn>(
            sample.vtable_slot(SLOT_IMFSAMPLE_SET_SAMPLE_DURATION),
        );
        let _ = f_time(sample.as_ptr(), pts);
        let _ = f_dur(sample.as_ptr(), dur);
    }
}

pub(super) enum ProcessOutResult {
    Frame(bool),
    NeedMoreInput,
    StreamChange,
    Fault,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct OutputStreamInfo {
    pub(super) mft_provides_samples: bool,
    pub(super) min_buffer_size: u32,
}

pub(super) fn mft_input_does_not_addref(mft: &RawCom) -> bool {
    #[repr(C)]
    struct InputStreamInfo {
        max_latency: i64,
        flags: u32,
        size: u32,
        max_lookahead: u32,
        alignment: u32,
    }
    type GetInfoFn = unsafe extern "system" fn(*mut c_void, u32, *mut InputStreamInfo) -> i32;
    let mut info = InputStreamInfo {
        max_latency: 0,
        flags: 0,
        size: 0,
        max_lookahead: 0,
        alignment: 0,
    };
    // SAFETY: Slot 6 of `IMFTransform` is `GetInputStreamInfo`.
    let hr = unsafe {
        let f: GetInfoFn = std::mem::transmute::<usize, GetInfoFn>(
            mft.vtable_slot(SLOT_IMFTRANSFORM_GET_INPUT_STREAM_INFO),
        );
        f(mft.as_ptr(), 0, &mut info)
    };
    // MFT_INPUT_STREAM_DOES_NOT_ADDREF (0x100)
    hr >= 0 && (info.flags & 0x100) != 0
}

pub(super) fn mft_get_output_stream_info(mft: &RawCom) -> Option<OutputStreamInfo> {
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
    // SAFETY: Slot 7 of `IMFTransform` is `GetOutputStreamInfo`.
    let hr = unsafe {
        let f: GetInfoFn = std::mem::transmute::<usize, GetInfoFn>(
            mft.vtable_slot(SLOT_IMFTRANSFORM_GET_OUTPUT_STREAM_INFO),
        );
        f(mft.as_ptr(), 0, &mut info)
    };
    if hr < 0 {
        return None;
    }
    // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES (0x100) | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES (0x200)
    Some(OutputStreamInfo {
        mft_provides_samples: (info.flags & 0x300) != 0,
        min_buffer_size: info.size,
    })
}

pub(super) fn mft_process_output(
    procs: &MfProcs,
    mft: &RawCom,
    codec: HwCodec,
    stream_info: OutputStreamInfo,
    out_sample_cache: &mut Option<(RawCom, RawCom, u32)>,
    out_bytes: &mut Vec<u8>,
) -> ProcessOutResult {
    let mft_provides = stream_info.mft_provides_samples;
    let mut out_buf = MftOutputDataBuffer {
        stream_id: 0,
        sample: ptr::null_mut(),
        status: 0,
        events: ptr::null_mut(),
    };
    if !mft_provides {
        let alloc_len = stream_info.min_buffer_size.max(512 * 1024);
        let can_reuse = matches!(out_sample_cache.as_ref(), Some((_, _, cap)) if *cap >= alloc_len);
        if !can_reuse {
            // Release any smaller cached COM sample/buffer before allocating the replacement.
            *out_sample_cache = None;
            let Some((samp, mem)) = alloc_sample_and_buffer(procs, alloc_len) else {
                return ProcessOutResult::Fault;
            };
            *out_sample_cache = Some((samp, mem, alloc_len));
        }
        let Some((samp, mem, _)) = out_sample_cache.as_ref() else {
            return ProcessOutResult::Fault;
        };
        type SetLenFn = unsafe extern "system" fn(*mut c_void, u32) -> i32;
        // SAFETY: Slot 6 of `IMFMediaBuffer` is `SetCurrentLength`; resetting to 0 before
        // `ProcessOutput` ensures no stale bytes from the previous frame are exposed.
        unsafe {
            let set_len: SetLenFn = std::mem::transmute::<usize, SetLenFn>(
                mem.vtable_slot(SLOT_IMFMEDIABUFFER_SET_CURRENT_LENGTH),
            );
            let _ = set_len(mem.as_ptr(), 0);
        }
        out_buf.sample = samp.as_ptr();
    }

    type ProcessOutFn =
        unsafe extern "system" fn(*mut c_void, u32, u32, *mut MftOutputDataBuffer, *mut u32) -> i32;
    let mut status = 0u32;
    // SAFETY: Slot 25 of `IMFTransform` is `ProcessOutput`.
    let hr = unsafe {
        let f: ProcessOutFn = std::mem::transmute::<usize, ProcessOutFn>(
            mft.vtable_slot(SLOT_IMFTRANSFORM_PROCESS_OUTPUT),
        );
        f(mft.as_ptr(), 0, 1, &mut out_buf, &mut status)
    };
    if !out_buf.events.is_null() {
        drop(RawCom(out_buf.events));
    }
    let mft_sample = (mft_provides && !out_buf.sample.is_null()).then_some(RawCom(out_buf.sample));
    if hr == MF_E_TRANSFORM_STREAM_CHANGE {
        return ProcessOutResult::StreamChange;
    }
    if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
        return ProcessOutResult::NeedMoreInput;
    }
    if hr < 0 {
        return ProcessOutResult::Fault;
    }
    let sample = if mft_provides {
        mft_sample.as_ref()
    } else {
        out_sample_cache.as_ref().map(|(s, _, _)| s)
    };
    let Some(sample) = sample else {
        return ProcessOutResult::NeedMoreInput;
    };

    type ContigFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    let mut contig_raw: *mut c_void = ptr::null_mut();
    // SAFETY: Slot 41 of `IMFSample` is `ConvertToContiguousBuffer`.
    let contig_hr = unsafe {
        let f: ContigFn = std::mem::transmute::<usize, ContigFn>(
            sample.vtable_slot(SLOT_IMFSAMPLE_CONVERT_TO_CONTIGUOUS_BUFFER),
        );
        f(sample.as_ptr(), &mut contig_raw)
    };
    if contig_hr < 0 || contig_raw.is_null() {
        return ProcessOutResult::NeedMoreInput;
    }
    let contig = RawCom(contig_raw);
    type LockFn = unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32;
    type UnlockFn = unsafe extern "system" fn(*mut c_void) -> i32;
    let mut data_ptr: *mut u8 = ptr::null_mut();
    let mut cur_len = 0u32;
    // SAFETY: Slot 3 of `IMFMediaBuffer` is `Lock`.
    let lock_hr = unsafe {
        let f: LockFn =
            std::mem::transmute::<usize, LockFn>(contig.vtable_slot(SLOT_IMFMEDIABUFFER_LOCK));
        f(
            contig.as_ptr(),
            &mut data_ptr,
            ptr::null_mut(),
            &mut cur_len,
        )
    };
    if lock_hr < 0 || data_ptr.is_null() || cur_len == 0 {
        return ProcessOutResult::NeedMoreInput;
    }
    // SAFETY: `data_ptr` is locked and valid for `cur_len` bytes.
    let slice = unsafe { std::slice::from_raw_parts(data_ptr, cur_len as usize) };
    out_bytes.clear();
    out_bytes.extend_from_slice(slice);
    // SAFETY: Slot 4 of `IMFMediaBuffer` is `Unlock`.
    unsafe {
        let unlock: UnlockFn =
            std::mem::transmute::<usize, UnlockFn>(contig.vtable_slot(SLOT_IMFMEDIABUFFER_UNLOCK));
        let _ = unlock(contig.as_ptr());
    }
    let is_key = has_idr_nal(out_bytes, codec);
    ProcessOutResult::Frame(is_key)
}

pub(super) fn has_idr_nal(annex_b: &[u8], codec: HwCodec) -> bool {
    let mut i = 0usize;
    let len = annex_b.len();
    while i + 3 <= len {
        let Some(&b0) = annex_b.get(i) else {
            break;
        };
        if b0 != 0 {
            i += 1;
            continue;
        }
        let sc_len = if annex_b.get(i + 1) == Some(&0) {
            if annex_b.get(i + 2) == Some(&1) {
                3usize
            } else if annex_b.get(i + 2) == Some(&0) && annex_b.get(i + 3) == Some(&1) {
                4usize
            } else {
                0usize
            }
        } else {
            0usize
        };
        if sc_len == 0 {
            i += 1;
            continue;
        }
        if let Some(&hdr) = annex_b.get(i + sc_len) {
            match codec {
                HwCodec::H264 => {
                    if (hdr & 0x1F) == 5 {
                        return true;
                    }
                }
                HwCodec::Hevc => {
                    let nal_type = (hdr >> 1) & 0x3F;
                    if (19..=21).contains(&nal_type) {
                        return true;
                    }
                }
            }
        }
        i += sc_len;
    }
    false
}
