//! Windows Hardware Low-Latency H.264 / HEVC Encoder via Media Foundation.
//!
//! Dynamically loads mfplat.dll and ole32.dll exclusively from System32
//! (LOAD_LIBRARY_SEARCH_SYSTEM32) so peerparty.exe adds zero static DLL imports and
//! passes `tools/dll-search-check.ps1` cleanly.

#![cfg(windows)]

mod ffi;

use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use super::HwCodec;
use ffi::*;
use peerparty_base::com::Guid;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

/// Probes whether Windows Media Foundation exposes at least one hardware H.264/HEVC encoder MFT.
pub fn probe_available_name() -> Option<&'static str> {
    let procs = MfProcs::load()?;
    let _guard = MfSessionGuard::init(procs)?;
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
    /// Hardware encoder emitted one or more Annex-B access units in `out_frames`.
    /// Call [`MfHardwareEncoder::take_out_frames`] to consume them.
    Frames,
    /// Encoder accepted the frame (or is warming up) and needs more input before output.
    NeedMoreInput,
    /// Hardware MFT faulted; caller should fail open to another encoder.
    Fault,
}

const MAX_SPARE_BUFS: usize = 4;
const MAX_SPARE_BUF_CAP: usize = 512 * 1024;

/// Active Media Foundation hardware low-latency H.264 / HEVC video encoder.
pub struct MfHardwareEncoder {
    procs: MfProcs,
    // Drop COM objects BEFORE `_mf_guard` shuts down MF/COM!
    codec_api: Option<RawCom>,
    event_gen: Option<RawCom>,
    output_sample: Option<(RawCom, RawCom, u32)>,
    sync_input: Option<(RawCom, RawCom)>,
    mft: RawCom,
    _mf_guard: MfSessionGuard,
    is_async: bool,
    input_does_not_addref: bool,
    pending_need_input: u32,
    pending_have_output: u32,
    pending_force_idr: bool,
    codec: HwCodec,
    width: u32,
    height: u32,
    fps: u32,
    frame_index: u64,
    nv12_len: usize,
    output_stream_info: Option<OutputStreamInfo>,
    out_frames: Vec<(Vec<u8>, bool)>,
    spare_bufs: Vec<Vec<u8>>,
    wait_timer: HANDLE,
}

// SAFETY: `MfHardwareEncoder` is exclusively owned and driven on the single Companion encoder thread.
unsafe impl Send for MfHardwareEncoder {}

impl Drop for MfHardwareEncoder {
    fn drop(&mut self) {
        if !self.wait_timer.is_null() {
            // SAFETY: `self.wait_timer` was created by `CreateWaitableTimerExW` and is live.
            unsafe { CloseHandle(self.wait_timer) };
        }
        let _ = mft_process_message(&self.mft, MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        let _ = mft_process_message(&self.mft, MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        mft_shutdown(&self.mft);
    }
}

/// Ensures an activated Async MFT is shut down (`IMFShutdown::Shutdown`) if configuration
/// fails partway through `MfHardwareEncoder::new()`.
struct MftInitGuard(Option<RawCom>);

impl MftInitGuard {
    fn get(&self) -> Option<&RawCom> {
        self.0.as_ref()
    }

    fn into_inner(mut self) -> Option<RawCom> {
        self.0.take()
    }
}

impl Drop for MftInitGuard {
    fn drop(&mut self) {
        if let Some(mft) = self.0.as_ref() {
            mft_shutdown(mft);
        }
    }
}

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
        let width = (width & !1).clamp(320, 7680);
        let height = (height & !1).clamp(240, 4320);
        let fps = fps.clamp(30, 144);
        let procs = MfProcs::load()?;
        let mf_guard = MfSessionGuard::init(procs)?;
        let subtype = match codec {
            HwCodec::H264 => MF_VIDEO_FORMAT_H264,
            HwCodec::Hevc => MF_VIDEO_FORMAT_HEVC,
        };
        let mft_guard = MftInitGuard(Some(activate_first_hw_mft(&procs, subtype)?));
        let mft = mft_guard.get()?;

        // Check whether this hardware MFT is Asynchronous (NVENC / AMD AMF / Intel QSV).
        let mut is_async = false;
        if let Some(attrs) = mft_get_attributes(mft)
            && mf_attr_get_u32(&attrs, &MF_TRANSFORM_ASYNC).unwrap_or(0) != 0
        {
            is_async = true;
            let _ = mf_attr_set_u32(&attrs, &MF_TRANSFORM_ASYNC_UNLOCK, 1);
        }
        let event_gen = if is_async {
            Some(mft.query(&IID_IMF_MEDIA_EVENT_GENERATOR)?)
        } else {
            None
        };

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
        set_bt709_colorimetry(&out_mt);
        if codec == HwCodec::H264 {
            // eAVEncH264VProfile_Main = 77 (universally supported by WebCodecs + MSE).
            let _ = mf_attr_set_u32(&out_mt, &MF_MT_MPEG2_PROFILE, 77);
        }
        if !mft_set_output_type(mft, 0, &out_mt) {
            return None;
        }

        // Configure NV12 input media type with matching BT.709 limited-range colorimetry.
        let in_mt = create_media_type(&procs)?;
        mf_attr_set_guid(&in_mt, &MF_MT_MAJOR_TYPE, &MF_MEDIATYPE_VIDEO).ok()?;
        mf_attr_set_guid(&in_mt, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_NV12).ok()?;
        mf_attr_set_u32(&in_mt, &MF_MT_INTERLACE_MODE, 2).ok()?;
        mf_attr_set_u64(&in_mt, &MF_MT_FRAME_SIZE, pack_u32_pair(width, height)).ok()?;
        mf_attr_set_u64(&in_mt, &MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).ok()?;
        set_bt709_colorimetry(&in_mt);
        if !mft_set_input_type(mft, 0, &in_mt) {
            return None;
        }

        // Apply VR-grade ultra-low-latency ICodecAPI properties.
        let codec_api = mft.query(&IID_ICODEC_API);
        if let Some(api) = codec_api.as_ref() {
            let _ = codec_api_set(api, &CODECAPI_AV_LOW_LATENCY_MODE, &Variant::bool_true());
            if !codec_api_set(
                api,
                &CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE,
                &Variant::u32(RATE_CONTROL_LOW_DELAY_VBR),
            ) {
                let _ = codec_api_set(
                    api,
                    &CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE,
                    &Variant::u32(RATE_CONTROL_CBR),
                );
            }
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

        let _ = mft_process_message(mft, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = mft_process_message(mft, MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        let input_does_not_addref = !is_async && mft_input_does_not_addref(mft);
        let output_stream_info = mft_get_output_stream_info(mft);

        let mft = mft_guard.into_inner()?;
        let nv12_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(3))
            .map(|n| n / 2)?;
        let _ = u32::try_from(nv12_len).ok()?;
        let wait_timer = if is_async {
            // SAFETY: Null parameters create an unnamed high-resolution waitable timer;
            // closed in `MfHardwareEncoder::drop` when non-null.
            unsafe {
                CreateWaitableTimerExW(
                    ptr::null(),
                    ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            }
        } else {
            ptr::null_mut()
        };
        Some(Self {
            procs,
            codec_api,
            event_gen,
            output_sample: None,
            sync_input: None,
            mft,
            _mf_guard: mf_guard,
            is_async,
            input_does_not_addref,
            pending_need_input: 0,
            pending_have_output: 0,
            pending_force_idr: false,
            codec,
            width,
            height,
            fps,
            frame_index: 0,
            nv12_len,
            output_stream_info,
            out_frames: Vec::new(),
            spare_bufs: Vec::new(),
            wait_timer,
        })
    }

    /// Takes the Annex-B access units emitted by the most recent [`Self::encode_rgba`] call.
    pub fn take_out_frames(&mut self) -> Vec<(Vec<u8>, bool)> {
        std::mem::take(&mut self.out_frames)
    }

    /// Restores the outer frame list container (clearing any leftover items and recycling their
    /// backing buffers) so subsequent frames avoid reallocating the outer `Vec`.
    pub fn restore_out_frames(&mut self, mut frames: Vec<(Vec<u8>, bool)>) {
        for (buf, _) in frames.drain(..) {
            self.recycle_frame_buf(buf);
        }
        self.out_frames = frames;
    }

    /// Returns a frame payload buffer to the small reusable pool to avoid 50-300 KB per-frame
    /// heap allocations at 60-144 Hz. Oversized buffers (e.g. huge IDR keyframes) are dropped
    /// back to the allocator rather than pinned indefinitely.
    pub fn recycle_frame_buf(&mut self, mut buf: Vec<u8>) {
        if buf.capacity() > 0
            && buf.capacity() <= MAX_SPARE_BUF_CAP
            && self.spare_bufs.len() < MAX_SPARE_BUFS
        {
            buf.clear();
            self.spare_bufs.push(buf);
        }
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

    /// Pumps queued async MFT events via non-blocking `MF_EVENT_FLAG_NO_WAIT` polling
    /// (optionally waiting up to `wait_ms` milliseconds for the first event so a stalled
    /// driver can never hang session teardown or disconnect indefinitely).
    /// Returns `false` on `MEError` or fatal failure.
    fn pump_async_events(&mut self, wait_ms: u32) -> bool {
        let Some(ev_gen) = self.event_gen.as_ref() else {
            return true;
        };
        let wait_timer = self.wait_timer;
        let (deadline, spin_until) = if wait_ms > 0 {
            let start = Instant::now();
            (
                Some(start + Duration::from_millis(u64::from(wait_ms))),
                Some(start + Duration::from_micros(50)),
            )
        } else {
            (None, None)
        };
        let mut got_any = false;
        let mut empty_waits = 0u32;
        loop {
            let mut drained = false;
            for _ in 0..8 {
                match event_gen_get_event(ev_gen, MF_EVENT_FLAG_NO_WAIT) {
                    Ok(Some(ME_TRANSFORM_NEED_INPUT)) => {
                        self.pending_need_input = self.pending_need_input.saturating_add(1);
                        drained = true;
                        got_any = true;
                    }
                    Ok(Some(ME_TRANSFORM_HAVE_OUTPUT)) => {
                        self.pending_have_output = self.pending_have_output.saturating_add(1);
                        drained = true;
                        got_any = true;
                    }
                    Ok(Some(ME_ERROR)) => return false,
                    Ok(Some(_)) => {
                        drained = true;
                    }
                    Ok(None) => break,
                    Err(()) => return false,
                }
            }
            if got_any || !drained {
                if got_any {
                    return true;
                }
                match deadline {
                    Some(end) => {
                        let now = Instant::now();
                        if now >= end {
                            return true;
                        }
                        // Spin-yield briefly (50 us), then wait on the high-resolution timer with
                        // light progressive backoff (1 ms -> 2 ms) to avoid 15.6 ms system-tick
                        // oversleep and cut CPU burn during stalls/warmup.
                        if spin_until.is_some_and(|s| now < s) {
                            std::hint::spin_loop();
                            std::thread::yield_now();
                        } else {
                            let ms = if empty_waits >= 4 { 2 } else { 1 };
                            empty_waits = empty_waits.saturating_add(1);
                            wait_high_res_ms(wait_timer, ms);
                        }
                    }
                    None => return true,
                }
            }
        }
    }

    /// Encodes one RGBA/BGRA frame into Annex-B H.264/HEVC access unit(s).
    ///
    /// For Async MFTs (NVENC/AMF/QSV), drains any queued `METransformHaveOutput` frames
    /// without discarding the new input frame, only runs BT.709 NV12 conversion once
    /// `METransformNeedInput` is ready, and latches `force_idr` across warm-up ticks.
    pub fn encode_rgba(
        &mut self,
        pixels: &[u8],
        stride: usize,
        is_bgra: bool,
        force_idr: bool,
    ) -> MfEncodeOutcome {
        let w = self.width as usize;
        let h = self.height as usize;
        let Some(min_stride) = w.checked_mul(4) else {
            return MfEncodeOutcome::Fault;
        };
        let Some(min_len) = stride.checked_mul(h) else {
            return MfEncodeOutcome::Fault;
        };
        if stride < min_stride || pixels.len() < min_len {
            return MfEncodeOutcome::Fault;
        }
        if force_idr {
            self.pending_force_idr = true;
        }

        let mut out_frames = std::mem::take(&mut self.out_frames);
        for (buf, _) in out_frames.drain(..) {
            self.recycle_frame_buf(buf);
        }
        if self.is_async {
            if !self.pump_async_events(0) {
                self.out_frames = out_frames;
                return MfEncodeOutcome::Fault;
            }
            if !self.drain_async_outputs(&mut out_frames) {
                self.out_frames = out_frames;
                return MfEncodeOutcome::Fault;
            }
            if self.pending_need_input == 0 && out_frames.is_empty() {
                if !self.pump_async_events(25) {
                    self.out_frames = out_frames;
                    return MfEncodeOutcome::Fault;
                }
                if !self.drain_async_outputs(&mut out_frames) {
                    self.out_frames = out_frames;
                    return MfEncodeOutcome::Fault;
                }
            }
            if self.pending_need_input == 0 {
                let outcome = if out_frames.is_empty() {
                    MfEncodeOutcome::NeedMoreInput
                } else {
                    MfEncodeOutcome::Frames
                };
                self.out_frames = out_frames;
                return outcome;
            }
            self.pending_need_input -= 1;
        }

        if self.pending_force_idr {
            self.pending_force_idr = false;
            self.force_keyframe();
        }
        let Ok(nv12_len_u32) = u32::try_from(self.nv12_len) else {
            self.out_frames = out_frames;
            return MfEncodeOutcome::Fault;
        };
        let transient = if !self.is_async && self.input_does_not_addref {
            if self.sync_input.is_none() {
                let Some(pair) = alloc_sample_and_buffer(&self.procs, nv12_len_u32) else {
                    self.out_frames = out_frames;
                    return MfEncodeOutcome::Fault;
                };
                self.sync_input = Some(pair);
            }
            None
        } else {
            let Some(pair) = alloc_sample_and_buffer(&self.procs, nv12_len_u32) else {
                self.out_frames = out_frames;
                return MfEncodeOutcome::Fault;
            };
            Some(pair)
        };
        let pair_ref = if transient.is_some() {
            transient.as_ref()
        } else {
            self.sync_input.as_ref()
        };
        let Some((sample, buf)) = pair_ref else {
            self.out_frames = out_frames;
            return MfEncodeOutcome::Fault;
        };
        let filled = fill_nv12_buffer(buf, self.nv12_len, |dst| {
            rgba_to_nv12_bt709(pixels, stride, w, h, is_bgra, dst);
        });
        if !filled {
            self.out_frames = out_frames;
            return MfEncodeOutcome::Fault;
        }
        let dur = 10_000_000i64 / i64::from(self.fps.max(1));
        let pts = (self.frame_index as i64).saturating_mul(dur);
        self.frame_index = self.frame_index.wrapping_add(1);
        sample_set_time(sample, pts, dur);

        if !mft_process_input(&self.mft, 0, sample) {
            self.out_frames = out_frames;
            return MfEncodeOutcome::Fault;
        }

        if self.is_async {
            let wait_ms = if out_frames.is_empty() && self.pending_have_output == 0 {
                25
            } else {
                0
            };
            if !self.pump_async_events(wait_ms) {
                self.out_frames = out_frames;
                return MfEncodeOutcome::Fault;
            }
            if !self.drain_async_outputs(&mut out_frames) {
                self.out_frames = out_frames;
                return MfEncodeOutcome::Fault;
            }
        } else if !self.drain_sync_output(&mut out_frames) {
            self.out_frames = out_frames;
            return MfEncodeOutcome::Fault;
        }

        let outcome = if out_frames.is_empty() {
            MfEncodeOutcome::NeedMoreInput
        } else {
            MfEncodeOutcome::Frames
        };
        self.out_frames = out_frames;
        outcome
    }

    fn ensure_output_stream_info(&mut self) -> Option<OutputStreamInfo> {
        if let Some(info) = self.output_stream_info {
            return Some(info);
        }
        let info = mft_get_output_stream_info(&self.mft)?;
        self.output_stream_info = Some(info);
        Some(info)
    }

    fn drain_async_outputs(&mut self, out: &mut Vec<(Vec<u8>, bool)>) -> bool {
        let mut frame_buf = self.spare_bufs.pop().unwrap_or_default();
        while self.pending_have_output > 0 {
            let Some(stream_info) = self.ensure_output_stream_info() else {
                self.recycle_frame_buf(frame_buf);
                return false;
            };
            self.pending_have_output -= 1;
            frame_buf.clear();
            match mft_process_output(
                &self.procs,
                &self.mft,
                self.codec,
                stream_info,
                &mut self.output_sample,
                &mut frame_buf,
            ) {
                ProcessOutResult::Frame(is_key) => {
                    out.push((std::mem::take(&mut frame_buf), is_key));
                    frame_buf = self.spare_bufs.pop().unwrap_or_default();
                }
                ProcessOutResult::NeedMoreInput => break,
                ProcessOutResult::StreamChange => {
                    // On Async MFTs, renegotiate the output type and wait for the next
                    // `METransformHaveOutput` event rather than calling `ProcessOutput` again.
                    if !self.renegotiate_output_type() {
                        self.recycle_frame_buf(frame_buf);
                        return false;
                    }
                    break;
                }
                ProcessOutResult::Fault => {
                    self.recycle_frame_buf(frame_buf);
                    return false;
                }
            }
        }
        self.recycle_frame_buf(frame_buf);
        true
    }

    fn drain_sync_output(&mut self, out: &mut Vec<(Vec<u8>, bool)>) -> bool {
        let mut frame_buf = self.spare_bufs.pop().unwrap_or_default();
        for _ in 0..2 {
            let Some(stream_info) = self.ensure_output_stream_info() else {
                self.recycle_frame_buf(frame_buf);
                return false;
            };
            frame_buf.clear();
            match mft_process_output(
                &self.procs,
                &self.mft,
                self.codec,
                stream_info,
                &mut self.output_sample,
                &mut frame_buf,
            ) {
                ProcessOutResult::Frame(is_key) => {
                    out.push((frame_buf, is_key));
                    return true;
                }
                ProcessOutResult::NeedMoreInput => {
                    self.recycle_frame_buf(frame_buf);
                    return true;
                }
                ProcessOutResult::StreamChange => {
                    if !self.renegotiate_output_type() {
                        self.recycle_frame_buf(frame_buf);
                        return false;
                    }
                }
                ProcessOutResult::Fault => {
                    self.recycle_frame_buf(frame_buf);
                    return false;
                }
            }
        }
        self.recycle_frame_buf(frame_buf);
        true
    }

    fn renegotiate_output_type(&mut self) -> bool {
        let Some(new_mt) = mft_get_output_available_type(&self.mft, 0, 0) else {
            return false;
        };
        set_bt709_colorimetry(&new_mt);
        if !mft_set_output_type(&self.mft, 0, &new_mt) {
            return false;
        }
        self.output_stream_info = mft_get_output_stream_info(&self.mft);
        true
    }
}

fn wait_high_res_ms(timer: HANDLE, ms: u32) {
    let clamped_ms = ms.max(1);
    if !timer.is_null() {
        // Relative due time in 100 ns units (negative = relative).
        let due: i64 = -(i64::from(clamped_ms) * 10_000);
        // SAFETY: `timer` is a live waitable timer handle and `due` is a valid stack local.
        if unsafe { SetWaitableTimer(timer, &due, 0, None, ptr::null(), 0) } != 0 {
            // Timeout guards against a timer that never fires.
            // SAFETY: `timer` is a valid live kernel handle.
            unsafe { WaitForSingleObject(timer, 50) };
            return;
        }
    }
    std::thread::sleep(Duration::from_millis(u64::from(clamped_ms)));
}

fn set_bt709_colorimetry(mt: &RawCom) {
    let _ = mf_attr_set_u32(mt, &MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709);
    let _ = mf_attr_set_u32(mt, &MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709);
    let _ = mf_attr_set_u32(mt, &MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709);
    let _ = mf_attr_set_u32(mt, &MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235);
}

/// Fast single-pass BT.709 RGBA/BGRA -> NV12 converter for Media Foundation encoder input.
pub(super) fn rgba_to_nv12_bt709(
    src: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    is_bgra: bool,
    dst: &mut [u8],
) {
    if is_bgra {
        rgba_to_nv12_bt709_inner::<true>(src, stride, w, h, dst);
    } else {
        rgba_to_nv12_bt709_inner::<false>(src, stride, w, h, dst);
    }
}

#[inline(always)]
fn load_rgb<const BGRA: bool>(p: [u8; 4]) -> (u16, u16, u16) {
    let [c0, c1, c2, _] = p;
    if BGRA {
        (u16::from(c2), u16::from(c1), u16::from(c0))
    } else {
        (u16::from(c0), u16::from(c1), u16::from(c2))
    }
}

#[inline(always)]
fn rgb_to_y_bt709(r: u16, g: u16, b: u16) -> u8 {
    // Range: [128, 56_228] fits in u16; ((...) >> 8) + 16 is strictly within [16, 235].
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8
}

fn rgba_to_nv12_bt709_inner<const BGRA: bool>(
    src: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    dst: &mut [u8],
) {
    if w == 0 || h == 0 {
        return;
    }
    let row_bytes = w * 4;
    let (y_plane, uv_plane) = dst.split_at_mut(w * h);
    let pairs = h / 2;
    let (y_pairs, y_tail) = y_plane.split_at_mut(pairs * 2 * w);
    for (cy, (y_pair, uv_row)) in y_pairs
        .chunks_exact_mut(2 * w)
        .zip(uv_plane.chunks_exact_mut(w))
        .enumerate()
    {
        let (y0, y1) = y_pair.split_at_mut(w);
        let (Some(r0), Some(r1)) = (
            src.get((cy * 2) * stride..(cy * 2) * stride + row_bytes),
            src.get((cy * 2 + 1) * stride..(cy * 2 + 1) * stride + row_bytes),
        ) else {
            return;
        };
        let (r0_chunks, r0_rem) = r0.as_chunks::<8>();
        let (r1_chunks, r1_rem) = r1.as_chunks::<8>();
        let (y0_chunks, y0_rem) = y0.as_chunks_mut::<2>();
        let (y1_chunks, y1_rem) = y1.as_chunks_mut::<2>();
        let (uv_chunks, _) = uv_row.as_chunks_mut::<2>();
        for ((((s0, s1), y0_out), y1_out), uv_out) in r0_chunks
            .iter()
            .zip(r1_chunks.iter())
            .zip(y0_chunks.iter_mut())
            .zip(y1_chunks.iter_mut())
            .zip(uv_chunks.iter_mut())
        {
            let &[a0, a1, a2, a3, a4, a5, a6, a7] = s0;
            let &[b0, b1, b2, b3, b4, b5, b6, b7] = s1;
            let (r00, g00, b00) = load_rgb::<BGRA>([a0, a1, a2, a3]);
            let (r01, g01, b01) = load_rgb::<BGRA>([a4, a5, a6, a7]);
            let (r10, g10, b10) = load_rgb::<BGRA>([b0, b1, b2, b3]);
            let (r11, g11, b11) = load_rgb::<BGRA>([b4, b5, b6, b7]);
            let [y00, y01] = y0_out;
            let [y10, y11] = y1_out;
            let [u_out, v_out] = uv_out;
            *y00 = rgb_to_y_bt709(r00, g00, b00);
            *y01 = rgb_to_y_bt709(r01, g01, b01);
            *y10 = rgb_to_y_bt709(r10, g10, b10);
            *y11 = rgb_to_y_bt709(r11, g11, b11);
            let r = ((r00 + r01 + r10 + r11) >> 2) as i16;
            let g = ((g00 + g01 + g10 + g11) >> 2) as i16;
            let b = ((b00 + b01 + b10 + b11) >> 2) as i16;
            // U range: [-28_687, 28_688] fits in i16; ((...) >> 8) + 128 is in [15, 240].
            *u_out = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).max(16) as u8;
            // V range: [-28_432, 28_688] fits in i16; ((...) >> 8) + 128 is in [16, 240].
            *v_out = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128) as u8;
        }
        if let (Some(p0), Some(p1), Some(o0), Some(o1)) = (
            r0_rem.as_chunks::<4>().0.first(),
            r1_rem.as_chunks::<4>().0.first(),
            y0_rem.first_mut(),
            y1_rem.first_mut(),
        ) {
            let (r0t, g0t, b0t) = load_rgb::<BGRA>(*p0);
            let (r1t, g1t, b1t) = load_rgb::<BGRA>(*p1);
            *o0 = rgb_to_y_bt709(r0t, g0t, b0t);
            *o1 = rgb_to_y_bt709(r1t, g1t, b1t);
        }
    }
    if h & 1 == 1
        && let Some(last_row) = src.get((h - 1) * stride..(h - 1) * stride + row_bytes)
    {
        for (p, y_out) in last_row.as_chunks::<4>().0.iter().zip(y_tail.iter_mut()) {
            let (r, g, b) = load_rgb::<BGRA>(*p);
            *y_out = rgb_to_y_bt709(r, g, b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_idr_nal_respects_codec_without_false_positives() {
        // H.264 SPS (0x67, type 7) + PPS (0x68, type 8) + non-IDR slice (0x26 = SEI with ref_idc=1)
        let h264_non_idr = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x26, 0x05];
        assert!(!has_idr_nal(&h264_non_idr, HwCodec::H264));
        // H.264 IDR (0x65, type 5)
        let h264_idr = [0, 0, 0, 1, 0x65, 0x88];
        assert!(has_idr_nal(&h264_idr, HwCodec::H264));
        // HEVC IDR_W_RADL (nal_type = 19 -> b0 = 19 << 1 = 0x26)
        assert!(has_idr_nal(&h264_non_idr, HwCodec::Hevc));
        // 3-byte start code and leading zero byte before 4-byte start code
        assert!(has_idr_nal(&[0, 0, 1, 0x65], HwCodec::H264));
        assert!(has_idr_nal(&[0, 0, 0, 0, 1, 0x65], HwCodec::H264));
        // Back-to-back start codes where 0x00 immediately follows the previous start code
        assert!(has_idr_nal(&[0, 0, 1, 0, 0, 1, 0x65], HwCodec::H264));
        // HEVC CRA_NUT (nal_type = 21 -> b0 = 21 << 1 = 0x2A)
        assert!(has_idr_nal(&[0, 0, 1, 0x2A, 0x01], HwCodec::Hevc));
        // Empty and truncated start codes
        assert!(!has_idr_nal(&[], HwCodec::H264));
        assert!(!has_idr_nal(&[0, 0, 1], HwCodec::H264));
        assert!(!has_idr_nal(&[0, 0, 0, 1], HwCodec::Hevc));
    }

    fn rgba_to_nv12_bt709_ref(
        src: &[u8],
        stride: usize,
        w: usize,
        h: usize,
        is_bgra: bool,
        dst: &mut [u8],
    ) {
        let (y_plane, uv_plane) = dst.split_at_mut(w * h);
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
                let (mut sr, mut sg, mut sb) = (0i32, 0i32, 0i32);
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
                let (r, g, b) = (sr >> 2, sg >> 2, sb >> 2);
                uv_row[cx * 2] =
                    (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
                uv_row[cx * 2 + 1] =
                    (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            }
        }
    }

    #[test]
    fn rgba_to_nv12_bt709_matches_reference_bit_for_bit() {
        let cases = [
            (0usize, 0usize, 0usize),
            (1, 1, 4),
            (2, 2, 8),
            (3, 3, 12),
            (4, 4, 16),
            (17, 13, 17 * 4 + 28),
            (16, 10, 16 * 4 + 16),
        ];
        for (w, h, stride) in cases {
            let mut src = vec![0xAAu8; stride * h];
            for y in 0..h {
                for x in 0..(w * 4) {
                    src[y * stride + x] =
                        ((x.wrapping_mul(37) ^ y.wrapping_mul(91) ^ (x + y)) & 0xFF) as u8;
                }
            }
            let nv12_len = w * h + (h / 2) * w;
            for is_bgra in [false, true] {
                let mut got = vec![0x5Au8; nv12_len];
                let mut want = vec![0x5Au8; nv12_len];
                rgba_to_nv12_bt709(&src, stride, w, h, is_bgra, &mut got);
                rgba_to_nv12_bt709_ref(&src, stride, w, h, is_bgra, &mut want);
                assert_eq!(
                    got, want,
                    "mismatch for w={w} h={h} stride={stride} bgra={is_bgra}"
                );
            }
        }
    }
}
