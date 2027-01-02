//! The microphone through Windows' Voice Capture DSP (CLSID_CWMAudioAEC, mfwmaaec.dll):
//! acoustic echo cancellation, noise suppression and automatic gain, done by Windows.
//! In system mode the DSP opens the microphone itself and takes the speakers' own
//! output (a loopback of the render device) as the echo reference, so it cancels
//! everything the speakers play: the other players' voices and the game's sound.
//!
//! The devices are the ones voice uses (endpoints.rs: the game's choice, else the
//! communications defaults), found by their place in the active endpoint lists, which
//! is how the DSP numbers them. Output is 16 kHz mono 16-bit, PeerParty's device format.
//! Silence plays on those speakers while it runs (see `Silence`).
//!
//! References: "Voice Capture DSP" and its properties (learn.microsoft.com/windows/
//! win32/medfound/voicecapturedmo, .../mfpkey-wmaaecma-...), the AECMicArray sample of
//! the Windows SDK samples (the system-mode loop: ProcessOutput into an IMediaBuffer of
//! our own), wmcodecdsp.h for the property ids.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::DEVICE_RATE;
use crate::log;

use super::com::{self, CAPTURE, Guid, Hresult, IID_UNKNOWN, PropVariant, RENDER, release, vcall};

const CLSID_AEC: Guid = Guid(
    0x745057C7,
    0xF353,
    0x4F2D,
    [0xA7, 0xEE, 0x58, 0x43, 0x44, 0x77, 0x73, 0x0E],
);
const IID_MEDIA_OBJECT: Guid = Guid(
    0xD8AD0F58,
    0x5494,
    0x4102,
    [0x97, 0xC5, 0xEC, 0x79, 0x8E, 0x59, 0xBC, 0xF4],
);
const IID_PROPERTY_STORE: Guid = Guid(
    0x886D8EEB,
    0x8CF2,
    0x4446,
    [0x8D, 0x02, 0xCD, 0xBA, 0x1D, 0xBD, 0xCF, 0x99],
);
const IID_MEDIA_BUFFER: Guid = Guid(
    0x59EFF8B9,
    0x938C,
    0x4A26,
    [0x82, 0xF2, 0x95, 0xCB, 0x84, 0xCD, 0xC8, 0x37],
);
const IID_AUDIO_CLIENT: Guid = Guid(
    0x1CB9AD4C,
    0xDBFA,
    0x4C32,
    [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
);
const IID_RENDER_CLIENT: Guid = Guid(
    0xF294ACFC,
    0x3146,
    0x4483,
    [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
);
const MEDIATYPE_AUDIO: Guid = Guid(0x73647561, 0, 0x10, [0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
const SUBTYPE_PCM: Guid = Guid(1, 0, 0x10, [0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
const FORMAT_WAVEFORMATEX: Guid = Guid(
    0x05589F81,
    0xC356,
    0x11CE,
    [0xBF, 0x01, 0x00, 0xAA, 0x00, 0x55, 0x59, 0x5A],
);
/// MFPKEY_WMAAECMA_*'s property set; the ids are PID_FIRST_USABLE (2) + n.
const AEC_KEYS: Guid = Guid(
    0x6F52C567,
    0x0360,
    0x4BD2,
    [0x96, 0x17, 0xCC, 0xBF, 0x14, 0x21, 0xC9, 0x39],
);
const SYSTEM_MODE: u32 = 2;
const DEVICE_INDEXES: u32 = 4;
const FEATURE_MODE: u32 = 5;
const FEATR_NS: u32 = 8;
const FEATR_AGC: u32 = 9;
const AUDCLNT_E_DEVICE_INVALIDATED: Hresult = 0x8889_0004_u32 as i32;
const AUDCLNT_E_SERVICE_NOT_RUNNING: Hresult = 0x8889_0010_u32 as i32;

fn is_fatal_audio_client_hr(hr: Hresult) -> bool {
    hr == AUDCLNT_E_DEVICE_INVALIDATED || hr == AUDCLNT_E_SERVICE_NOT_RUNNING
}

fn set_prop(store: usize, pid: u32, vt: u16, value: i32) -> bool {
    #[repr(C)]
    struct Key(Guid, u32);
    let key = Key(AEC_KEYS, pid);
    let mut v = PropVariant {
        vt,
        reserved: [0; 3],
        value: [0; 2],
    };
    v.value[0] = value as u32 as u64;
    vcall!(
        store,
        6,
        fn(*const Key, *const PropVariant) -> Hresult,
        &key,
        &v
    ) >= 0
}

/// The place of endpoint `id` among the active endpoints of `flow`.
fn index_of(enumerator: usize, flow: u32, id: &str) -> Option<u32> {
    let mut found = None;
    for (i, dev) in com::active_devices(enumerator, flow)
        .into_iter()
        .enumerate()
    {
        if found.is_none() && com::device_id(dev).as_deref() == Some(id) {
            found = Some(i as u32);
        }
        // SAFETY: `dev` is a live `IMMDevice` returned by `com::active_devices`.
        unsafe { release(dev) };
    }
    found
}

/// An IMediaBuffer of our own that the DSP writes into.
#[repr(C)]
struct Buffer {
    vtbl: *const BufferVtbl,
    refs: AtomicU32,
    len: u32,
    data: Vec<u8>,
}

#[repr(C)]
struct BufferVtbl {
    qi: unsafe extern "system" fn(*mut Buffer, *const Guid, *mut usize) -> Hresult,
    add_ref: unsafe extern "system" fn(*mut Buffer) -> u32,
    release: unsafe extern "system" fn(*mut Buffer) -> u32,
    set_length: unsafe extern "system" fn(*mut Buffer, u32) -> Hresult,
    max_length: unsafe extern "system" fn(*mut Buffer, *mut u32) -> Hresult,
    get: unsafe extern "system" fn(*mut Buffer, *mut *mut u8, *mut u32) -> Hresult,
}

static BUFFER_VTBL: BufferVtbl = BufferVtbl {
    qi: buf_qi,
    add_ref: buf_add_ref,
    release: buf_release,
    set_length: buf_set_length,
    max_length: buf_max_length,
    get: buf_get,
};

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn buf_qi(this: *mut Buffer, iid: *const Guid, out: *mut usize) -> Hresult {
        if out.is_null() {
            return 0x8000_4003_u32 as i32; // E_POINTER
        }
        if this.is_null() || iid.is_null() {
            // SAFETY: `out` was verified non-null above and points to the caller's out-parameter.
            unsafe { *out = 0 };
            return 0x8000_4003_u32 as i32; // E_POINTER
        }
        // SAFETY: `iid` was verified non-null above and COM callers pass a valid `REFIID`.
        let iid = unsafe { &*iid };
        if iid == &IID_MEDIA_BUFFER || iid == &IID_UNKNOWN {
            // SAFETY: `this` and `out` were verified non-null above and `this` points to a live `Buffer`.
            unsafe {
                (*this).refs.fetch_add(1, Ordering::AcqRel);
                *out = this as usize;
            }
            0
        } else {
            // SAFETY: `out` was verified non-null above and points to the caller's out-parameter.
            unsafe { *out = 0 };
            0x8000_4002_u32 as i32 // E_NOINTERFACE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn buf_add_ref(this: *mut Buffer) -> u32 {
        if this.is_null() {
            return 0;
        }
        // SAFETY: `this` was verified non-null above and points to a live `Buffer`.
        unsafe { (*this).refs.fetch_add(1, Ordering::AcqRel).saturating_add(1) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// The buffer lives in `Capture` (a Box), so the count only tracks the DSP's references.
    unsafe extern "system" fn buf_release(this: *mut Buffer) -> u32 {
        if this.is_null() {
            return 0;
        }
        // SAFETY: `this` was verified non-null above and points to a live `Buffer`.
        let refs = unsafe { &(*this).refs };
        let mut cur = refs.load(Ordering::Acquire);
        loop {
            if cur == 0 {
                return 0;
            }
            let next = cur - 1;
            match refs.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return next,
                Err(actual) => cur = actual,
            }
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn buf_set_length(this: *mut Buffer, len: u32) -> Hresult {
        if this.is_null() {
            return 0x8000_4003_u32 as i32; // E_POINTER
        }
        // SAFETY: `this` was verified non-null above; the DSP calls `IMediaBuffer` methods exclusively on `Capture`'s buffer.
        let b = unsafe { &mut *this };
        if len as usize > b.data.len() {
            return 0x8007_0057_u32 as i32; // E_INVALIDARG
        }
        b.len = len;
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn buf_max_length(this: *mut Buffer, out: *mut u32) -> Hresult {
        if this.is_null() || out.is_null() {
            return 0x8000_4003_u32 as i32; // E_POINTER
        }
        // SAFETY: `this` and `out` were verified non-null above and point to a live `Buffer` and caller out-parameter.
        unsafe { *out = (*this).data.len() as u32 };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn buf_get(this: *mut Buffer, data: *mut *mut u8, len: *mut u32) -> Hresult {
        if this.is_null() {
            return 0x8000_4003_u32 as i32; // E_POINTER
        }
        // SAFETY: `this` was verified non-null above and points to a live `Buffer`.
        let b = unsafe { &mut *this };
        // SAFETY: Each out-parameter pointer is checked for null before writing.
        unsafe {
            if !data.is_null() {
                *data = b.data.as_mut_ptr();
            }
            if !len.is_null() {
                *len = b.len;
            }
        }
        0
    }
}

use super::WaveFormatEx;

#[repr(C)]
struct MediaType {
    major: Guid,
    sub: Guid,
    fixed_size: i32,
    temporal: i32,
    sample_size: u32,
    format_type: Guid,
    unk: usize,
    format_len: u32,
    format: *const WaveFormatEx,
}

#[repr(C)]
struct OutputBuffer {
    buffer: *mut Buffer,
    status: u32,
    timestamp: i64,
    length: i64,
}

/// How often to top up the 100 ms silence render buffer instead of issuing COM calls on every 10 ms poll.
const SILENCE_TOP_UP_EVERY: Duration = Duration::from_millis(40);

/// Silence played on the speakers the DSP listens to. Its echo reference is a loopback
/// of that device, and a loopback hands out nothing while nothing plays: without this
/// the DSP waits, and the microphone sends nothing, until some sound plays.
struct Silence {
    client: usize,
    render: usize,
    frames: u32,
    started: bool,
    last_top_up: Option<Instant>,
}

impl Silence {
    fn start(device: usize) -> Option<Silence> {
        let mut client = 0usize;
        if vcall!(
            device,
            3,
            fn(*const Guid, u32, *const c_void, *mut usize) -> Hresult,
            &IID_AUDIO_CLIENT,
            0x17,
            std::ptr::null(),
            &mut client
        ) < 0
            || client == 0
        {
            return None;
        }
        let mut format: *mut c_void = std::ptr::null_mut();
        let ok = vcall!(client, 8, fn(*mut *mut c_void) -> Hresult, &mut format) >= 0
            && !format.is_null()
            && vcall!(
                client,
                3,
                fn(u32, u32, i64, i64, *const c_void, *const Guid) -> Hresult,
                0,
                0,
                1_000_000,
                0,
                format,
                std::ptr::null()
            ) >= 0;
        if !format.is_null() {
            // SAFETY: `format` was allocated by `IAudioClient::GetMixFormat` via COM task memory.
            unsafe { com::CoTaskMemFree(format) };
        }
        let mut render = 0usize;
        let mut frames = 0u32;
        if !ok
            || vcall!(client, 4, fn(*mut u32) -> Hresult, &mut frames) < 0
            || frames == 0
            || vcall!(
                client,
                14,
                fn(*const Guid, *mut usize) -> Hresult,
                &IID_RENDER_CLIENT,
                &mut render
            ) < 0
            || render == 0
        {
            // SAFETY: `client` is a live `IAudioClient` owned by `Silence::start`.
            unsafe { release(client) };
            return None;
        }
        let mut s = Silence {
            client,
            render,
            frames,
            started: false,
            last_top_up: None,
        };
        if !s.top_up() || vcall!(client, 10, fn() -> Hresult) < 0 {
            return None;
        }
        s.started = true;
        Some(s)
    }

    /// Fills what the device has played since with more silence.
    /// Returns `false` if the audio client was invalidated or the Windows Audio service
    /// stopped so the caller can tear down and reopen AEC + silence.
    fn top_up(&mut self) -> bool {
        if self
            .last_top_up
            .is_some_and(|t| t.elapsed() < SILENCE_TOP_UP_EVERY)
        {
            return true;
        }
        let mut padding = 0u32;
        let hr = vcall!(self.client, 6, fn(*mut u32) -> Hresult, &mut padding);
        if hr < 0 {
            return !is_fatal_audio_client_hr(hr);
        }
        let free = self.frames.saturating_sub(padding);
        let mut data: *mut u8 = std::ptr::null_mut();
        if free > 0 {
            let hr = vcall!(
                self.render,
                3,
                fn(u32, *mut *mut u8) -> Hresult,
                free,
                &mut data
            );
            if hr < 0 {
                return !is_fatal_audio_client_hr(hr);
            }
            let hr = vcall!(self.render, 4, fn(u32, u32) -> Hresult, free, 2); // AUDCLNT_BUFFERFLAGS_SILENT
            if hr < 0 {
                return !is_fatal_audio_client_hr(hr);
            }
        }
        self.last_top_up = Some(Instant::now());
        true
    }
}

impl Drop for Silence {
    fn drop(&mut self) {
        if self.started {
            vcall!(self.client, 11, fn() -> Hresult);
        }
        // SAFETY: `self.render` is a live `IAudioRenderClient` owned by `Silence`.
        unsafe { release(self.render) };
        // SAFETY: `self.client` is a live `IAudioClient` owned by `Silence`.
        unsafe { release(self.client) };
    }
}

/// The DSP, running: read it every few milliseconds.
///
/// Intentionally `!Send` and `!Sync` (thread-affine to the COM apartment that called
/// [`Capture::open`]): `Buffer` holds a raw vtable pointer, so all creation, `read()`,
/// and `Drop` calls stay on the single dedicated capture thread (`devices::loops::capture_loop`).
pub struct Capture {
    dmo: usize,
    buf: Box<Buffer>,
    silence: Option<Silence>,
}

impl Capture {
    /// Starts the DSP on microphone `mic` and speakers `speakers` (endpoint ids). None
    /// when Windows doesn't have it, or there's no such microphone.
    pub fn open(mic: &str, speakers: Option<&str>) -> Option<Capture> {
        let Some(enumerator) = com::enumerator() else {
            log!("voice: no audio endpoints; echo cancellation off");
            return None;
        };
        let silence = speakers
            .and_then(|id| com::device_by_id(enumerator, id))
            .and_then(|d| {
                let s = Silence::start(d);
                // SAFETY: `d` is a live `IMMDevice` returned by `com::device_by_id`.
                unsafe { release(d) };
                s
            });
        let speakers = speakers.and_then(|id| index_of(enumerator, RENDER, id));
        let mic = index_of(enumerator, CAPTURE, mic);
        // SAFETY: `enumerator` is a live `IMMDeviceEnumerator` returned by `com::enumerator`.
        unsafe { release(enumerator) };
        let mic = mic?;
        let mut dmo = 0usize;
        // SAFETY: `CLSID_AEC` and `IID_MEDIA_OBJECT` are valid static GUIDs, outer is null, and `dmo` is a valid out-pointer.
        let hr = unsafe {
            com::CoCreateInstance(&CLSID_AEC, std::ptr::null(), 1, &IID_MEDIA_OBJECT, &mut dmo)
        };
        if hr < 0 || dmo == 0 {
            log!(
                "voice: Windows' Voice Capture DSP isn't available ({hr:#x}); echo cancellation off"
            );
            return None;
        }
        let mut store = 0usize;
        let ok = vcall!(dmo, 0, fn(*const Guid, *mut usize) -> Hresult, &IID_PROPERTY_STORE, &mut store) >= 0
            && store != 0
            && set_prop(store, SYSTEM_MODE, 3, 0) // VT_I4 SINGLE_CHANNEL_AEC
            && set_prop(store, DEVICE_INDEXES, 3, pack_device_indexes(mic, speakers))
            && set_prop(store, FEATURE_MODE, 11, -1) // VT_BOOL VARIANT_TRUE
            && set_prop(store, FEATR_NS, 3, 1)
            && set_prop(store, FEATR_AGC, 11, -1);
        // SAFETY: `store` is either 0 (no-op in `release`) or a live `IPropertyStore` returned by `QueryInterface`.
        unsafe { release(store) };
        if !ok {
            log!("voice: Voice Capture DSP refused its settings; echo cancellation off");
            // SAFETY: `dmo` is a live `IMediaObject` returned by `CoCreateInstance`.
            unsafe { release(dmo) };
            return None;
        }
        let wf = WaveFormatEx {
            format_tag: 1,
            channels: 1,
            samples_per_sec: DEVICE_RATE,
            avg_bytes_per_sec: DEVICE_RATE * 2,
            block_align: 2,
            bits_per_sample: 16,
            cb_size: 0,
        };
        let mt = MediaType {
            major: MEDIATYPE_AUDIO,
            sub: SUBTYPE_PCM,
            fixed_size: 1,
            temporal: 0,
            sample_size: 2,
            format_type: FORMAT_WAVEFORMATEX,
            unk: 0,
            format_len: size_of::<WaveFormatEx>() as u32,
            format: &wf,
        };
        let hr = vcall!(dmo, 9, fn(u32, *const MediaType, u32) -> Hresult, 0, &mt, 0);
        let hr2 = if hr >= 0 {
            vcall!(dmo, 18, fn() -> Hresult)
        } else {
            hr
        };
        if hr2 < 0 {
            log!("voice: Voice Capture DSP didn't start ({hr2:#x}); echo cancellation off");
            // SAFETY: `dmo` is a live `IMediaObject` returned by `CoCreateInstance`.
            unsafe { release(dmo) };
            return None;
        }
        // A second of audio; the DSP hands out 10 ms at a time.
        let buf = Box::new(Buffer {
            vtbl: &BUFFER_VTBL,
            refs: AtomicU32::new(1),
            len: 0,
            data: vec![0; DEVICE_RATE as usize * 2],
        });
        Some(Capture { dmo, buf, silence })
    }

    /// The samples the DSP has ready (cleaned microphone audio), appended to `out`.
    /// False when the DSP failed (the microphone went away).
    pub fn read(&mut self, out: &mut Vec<i16>) -> bool {
        if let Some(s) = &mut self.silence
            && !s.top_up()
        {
            log!("voice: AEC silence render client invalidated; reopening Voice Capture DSP");
            return false;
        }
        for _ in 0..64 {
            self.buf.len = 0;
            let mut ob = OutputBuffer {
                buffer: &mut *self.buf,
                status: 0,
                timestamp: 0,
                length: 0,
            };
            let mut status = 0u32;
            let hr = vcall!(
                self.dmo,
                22,
                fn(u32, u32, *mut OutputBuffer, *mut u32) -> Hresult,
                0,
                1,
                &mut ob,
                &mut status
            );
            if hr < 0 {
                log!("voice: Voice Capture DSP stopped ({hr:#x})");
                return false;
            }
            let n = (self.buf.len as usize).min(self.buf.data.len()) / 2;
            if let Some(bytes) = self.buf.data.get(..n * 2) {
                append_pcm_le_i16(bytes, out);
            }
            // DMO_OUTPUT_DATA_BUFFERF_INCOMPLETE: more is ready.
            if ob.status & 0x0100_0000 == 0 || n == 0 {
                return true;
            }
        }
        true
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        vcall!(self.dmo, 19, fn() -> Hresult); // FreeStreamingResources
        // SAFETY: `self.dmo` is a live `IMediaObject` owned by `Capture`.
        unsafe { release(self.dmo) };
    }
}

/// Decodes complete little-endian `i16` PCM frames from `data` into `out`.
fn append_pcm_le_i16(data: &[u8], out: &mut Vec<i16>) {
    out.extend(
        data.as_chunks::<2>()
            .0
            .iter()
            .map(|&b| i16::from_le_bytes(b)),
    );
}

/// Packs `(mic, speakers)` into `MFPKEY_WMAAECMA_DEVICE_INDEXES`: high 16 bits are the
/// render endpoint index (or `-1` / `0xFFFF` for the default render device when `None`),
/// low 16 bits are the capture endpoint index.
fn pack_device_indexes(mic: u32, speakers: Option<u32>) -> i32 {
    let spk = speakers.map_or(-1i32, |i| i as i32);
    (spk << 16) | (mic as i32 & 0xFFFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_indexes_use_minus_one_for_default_speakers_and_reject_null_com_ptrs() {
        assert_eq!(pack_device_indexes(3, None), (-1i32 << 16) | 3);
        assert_eq!(pack_device_indexes(2, Some(5)), (5i32 << 16) | 2);
        assert_eq!(pack_device_indexes(0, Some(0)), 0);

        let mut buf = Box::new(Buffer {
            vtbl: &BUFFER_VTBL,
            refs: AtomicU32::new(1),
            len: 0,
            data: vec![0; 16],
        });
        let e_pointer = 0x8000_4003_u32 as i32;
        assert_eq!(
            // SAFETY: Testing `buf_qi` with a valid `buf`/`iid` and null `out` parameter.
            unsafe { buf_qi(&mut *buf, &IID_MEDIA_BUFFER, std::ptr::null_mut()) },
            e_pointer
        );
        let mut out = 0xdeadusize;
        assert_eq!(
            // SAFETY: Testing `buf_qi` with a valid `buf`/`out` and null `iid` parameter.
            unsafe { buf_qi(&mut *buf, std::ptr::null(), &mut out) },
            e_pointer
        );
        assert_eq!(out, 0);
        out = 0xdeadusize;
        assert_eq!(
            // SAFETY: Testing `buf_qi` with a null `this` pointer and valid `iid`/`out`.
            unsafe { buf_qi(std::ptr::null_mut(), &IID_MEDIA_BUFFER, &mut out) },
            e_pointer
        );
        assert_eq!(out, 0);
        assert_eq!(
            // SAFETY: Testing `buf_max_length` with a valid `buf` and null `out` parameter.
            unsafe { buf_max_length(&mut *buf, std::ptr::null_mut()) },
            e_pointer
        );
        let mut max = 0u32;
        assert_eq!(
            // SAFETY: Testing `buf_max_length` with a null `this` pointer and valid `out`.
            unsafe { buf_max_length(std::ptr::null_mut(), &mut max) },
            e_pointer
        );
        assert_eq!(
            // SAFETY: Testing `buf_set_length` with a null `this` pointer.
            unsafe { buf_set_length(std::ptr::null_mut(), 0) },
            e_pointer
        );
        assert_eq!(
            // SAFETY: Testing `buf_get` with null `this`, `data`, and `len` pointers.
            unsafe {
                buf_get(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            e_pointer
        );
        // SAFETY: Testing `buf_add_ref` with a null `this` pointer.
        assert_eq!(unsafe { buf_add_ref(std::ptr::null_mut()) }, 0);
        // SAFETY: Testing `buf_release` with a null `this` pointer.
        assert_eq!(unsafe { buf_release(std::ptr::null_mut()) }, 0);
        // SAFETY: `buf` is a live boxed `Buffer` for the remaining refcount checks.
        assert_eq!(unsafe { buf_add_ref(&mut *buf) }, 2);
        // SAFETY: `buf` is a live boxed `Buffer` with refcount 2.
        assert_eq!(unsafe { buf_release(&mut *buf) }, 1);
        // SAFETY: `buf` is a live boxed `Buffer` with refcount 1.
        assert_eq!(unsafe { buf_release(&mut *buf) }, 0);
        // SAFETY: `buf` is a live boxed `Buffer` with refcount 0 (saturating release).
        assert_eq!(unsafe { buf_release(&mut *buf) }, 0);
    }

    /// Opens the DSP on this PC's devices and reads a moment of audio (skipped without
    /// a microphone).
    #[test]
    fn the_dsp_hands_out_16k_audio() {
        let snap = super::super::endpoints::snapshot();
        let speakers = snap.output.communications.clone();
        let Some(mut c) = snap
            .input
            .communications
            .as_deref()
            .and_then(|mic| Capture::open(mic, speakers.as_deref()))
        else {
            eprintln!("no microphone or no DSP: skipped");
            return;
        };
        let mut got = Vec::new();
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_millis(1500) {
            assert!(c.read(&mut got));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        eprintln!("DSP: {} samples in {:?}", got.len(), start.elapsed());
        // Roughly real time once it's running (it may take a moment to start).
        assert!(
            got.len() > DEVICE_RATE as usize / 10,
            "{} samples",
            got.len()
        );
    }

    #[test]
    fn fatal_audio_client_hresults_trigger_reopen() {
        assert!(is_fatal_audio_client_hr(AUDCLNT_E_DEVICE_INVALIDATED));
        assert!(is_fatal_audio_client_hr(AUDCLNT_E_SERVICE_NOT_RUNNING));
        assert!(!is_fatal_audio_client_hr(0));
        assert!(!is_fatal_audio_client_hr(0x8889_0006_u32 as i32)); // AUDCLNT_E_BUFFER_TOO_LARGE
    }

    #[test]
    fn wave_format_ex_matches_win32_abi() {
        assert_eq!(size_of::<WaveFormatEx>(), 18);
        assert_eq!(std::mem::offset_of!(WaveFormatEx, format_tag), 0);
        assert_eq!(std::mem::offset_of!(WaveFormatEx, channels), 2);
        assert_eq!(std::mem::offset_of!(WaveFormatEx, samples_per_sec), 4);
        assert_eq!(std::mem::offset_of!(WaveFormatEx, avg_bytes_per_sec), 8);
        assert_eq!(std::mem::offset_of!(WaveFormatEx, block_align), 12);
        assert_eq!(std::mem::offset_of!(WaveFormatEx, bits_per_sample), 14);
        assert_eq!(std::mem::offset_of!(WaveFormatEx, cb_size), 16);
    }

    #[test]
    fn append_pcm_le_i16_matches_empty_even_and_odd_inputs() {
        let mut out = Vec::new();
        append_pcm_le_i16(&[], &mut out);
        assert!(out.is_empty());

        let even = [0x01, 0x00, 0xFF, 0xFF, 0x00, 0x80, 0xFF, 0x7F];
        append_pcm_le_i16(&even, &mut out);
        assert_eq!(out, vec![1, -1, i16::MIN, i16::MAX]);

        let mut odd_out = Vec::new();
        let odd = [0x34, 0x12, 0xAB, 0xCD, 0x99];
        append_pcm_le_i16(&odd, &mut odd_out);
        let expected: Vec<i16> = (0..odd.len() / 2)
            .map(|i| i16::from_le_bytes([odd[i * 2], odd[i * 2 + 1]]))
            .collect();
        assert_eq!(odd_out, expected);
    }
}
