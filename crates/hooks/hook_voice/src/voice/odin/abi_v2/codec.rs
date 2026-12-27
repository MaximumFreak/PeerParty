//! Decoder and encoder exports for ODIN Voice 2.x.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;

use super::super::state::{
    MAX_DATAGRAM_LEN, MAX_RING_SAMPLES, convert_interleaved_f32, push_ring, rms_dbfs,
};
use super::super::x64::{active, real};
use super::STATE;
use super::types::{
    DecoderState, EffectKind, EncoderState, OPUS_FRAME_SAMPLES, OPUS_RATE, OdinAudioEvents,
    OdinCustomEffectCallback, OdinDecoder, OdinDecoderEventCallback, OdinDecoderStats, OdinEncoder,
    OdinEncoderEventCallback, OdinError, OdinPipeline, OdinPosition, PipelineState, err,
    pack_v2_audio_datagram, unpack_v2_audio_datagram,
};

// ---- Decoder (10 exports) ----

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_create(
        sample_rate: u32,
        stereo: bool,
        out_decoder: *mut *mut OdinDecoder,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_create, unsafe extern "C" fn(u32, bool, *mut *mut OdinDecoder) -> OdinError, sample_rate, stereo, out_decoder);
            return OdinError::InitializationFailed;
        }
        if out_decoder.is_null() {
            return err(OdinError::ArgumentNull, "out_decoder is null");
        }
        if !(8_000..=192_000).contains(&sample_rate) {
            return err(OdinError::ArgumentOutOfBounds, "sample_rate out of bounds");
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let id = s.alloc_id();
        let pipe_id = s.alloc_id();
        let raw_dec = Box::into_raw(Box::new(OdinDecoder { id }));
        let raw_pipe = Box::into_raw(Box::new(OdinPipeline { id: pipe_id }));
        s.pipelines.insert(pipe_id, PipelineState::new());
        s.decoders.insert(
            id,
            DecoderState {
                ptr: raw_dec as usize,
                pipeline_ptr: raw_pipe as usize,
                sample_rate,
                channels: if stereo { 2 } else { 1 },
                pcm_out: VecDeque::new(),
                active_channels: 0,
                positions: BTreeMap::new(),
                is_silent: true,
                stats: OdinDecoderStats::default(),
                event_filter: 0,
                event_cb: None,
                opus: None,
            },
        );
        // SAFETY: `out_decoder` was verified non-null above.
        unsafe { out_decoder.write(raw_dec) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_get_pipeline(decoder: *mut OdinDecoder) -> *const OdinPipeline {
        if !active() {
            fwd!(odin_decoder_get_pipeline, unsafe extern "C" fn(*mut OdinDecoder) -> *const OdinPipeline, decoder);
            return std::ptr::null();
        }
        if decoder.is_null() {
            return std::ptr::null();
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.decoders
            .get(&id)
            .map_or(std::ptr::null(), |d| d.pipeline_ptr as *const OdinPipeline)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_push(
        decoder: *mut OdinDecoder,
        datagram: *const u8,
        datagram_length: u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_push, unsafe extern "C" fn(*mut OdinDecoder, *const u8, u32) -> OdinError, decoder, datagram, datagram_length);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || (datagram_length > 0 && datagram.is_null()) {
            return err(OdinError::ArgumentNull, "decoder or datagram is null");
        }
        if datagram_length as usize > MAX_DATAGRAM_LEN {
            return err(OdinError::ArgumentTooLarge, "datagram too large");
        }
        if datagram_length > 0
            && !crate::sys::read::readable(datagram as usize, datagram_length as usize)
        {
            return err(OdinError::ArgumentNull, "datagram unreadable");
        }
        let bytes = if datagram_length == 0 {
            &[]
        } else {
            // SAFETY: `datagram` was verified non-null and readable for `datagram_length` bytes.
            unsafe { std::slice::from_raw_parts(datagram, datagram_length as usize) }
        };
        let Some(unpacked) = unpack_v2_audio_datagram(bytes) else {
            return err(OdinError::AudioDecodingFailed, "unrecognized datagram format");
        };

        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let mut notify: Option<(OdinDecoderEventCallback, usize, i32, usize)> = None;
        let mut custom_effects: Vec<(OdinCustomEffectCallback, usize)> = Vec::new();
        let mut decoded_pcm: Vec<f32>;

        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(dec) = s.decoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
            };
            dec.stats.packets_received = dec.stats.packets_received.saturating_add(1);
            dec.active_channels = unpacked.channel_mask;

            let pos_changed = dec.positions != unpacked.positions;
            if pos_changed {
                dec.positions = unpacked.positions;
            }

            let src_ch = unpacked.channels;
            let raw_f32 = if unpacked.is_opus {
                if dec.opus.as_ref().is_none_or(|(c, _)| *c != src_ch) {
                    let Ok(d) = rusty_opus::OpusDecoder::new(OPUS_RATE as i32, src_ch) else {
                        return err(OdinError::AudioCodecCreationFailed, "opus decoder init failed");
                    };
                    dec.opus = Some((src_ch, Box::new(d)));
                }
                let mut pcm = vec![0.0f32; OPUS_FRAME_SAMPLES * src_ch];
                let ok = if let Some((_, d)) = dec.opus.as_mut() {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        d.decode(unpacked.payload, OPUS_FRAME_SAMPLES, &mut pcm)
                    }))
                    .ok()
                    .and_then(Result::ok)
                    .is_some()
                } else {
                    false
                };
                if !ok {
                    return err(OdinError::AudioDecodingFailed, "opus decode failed");
                }
                pcm
            } else {
                if !unpacked.payload.len().is_multiple_of(2) {
                    return err(
                        OdinError::AudioDecodingFailed,
                        "unaligned PCM payload length",
                    );
                }
                unpacked
                    .payload
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
                    .collect()
            };

            decoded_pcm = convert_interleaved_f32(
                &raw_f32,
                OPUS_RATE,
                src_ch,
                dec.sample_rate,
                dec.channels,
            );

            // SAFETY: `dec.pipeline_ptr` is owned by `dec` and stays valid for `dec`'s lifetime.
            let pipe_id = unsafe { (*(dec.pipeline_ptr as *const OdinPipeline)).id };
            if pos_changed
                && let Some((cb, ud)) = dec.event_cb
                && (dec.event_filter & (OdinAudioEvents::PositionsChanged as i32)) != 0
            {
                notify = Some((cb, dec.ptr, OdinAudioEvents::PositionsChanged as i32, ud));
            }
            if let Some(pipe) = s.pipelines.get(&pipe_id) {
                for eff in &pipe.effects {
                    if let EffectKind::Custom {
                        callback,
                        user_data,
                    } = eff.kind
                    {
                        custom_effects.push((callback, user_data));
                    }
                }
            }
        }

        let mut silent = rms_dbfs(&decoded_pcm) <= -65.0;
        for (cb, ud) in custom_effects {
            // SAFETY: `cb` is the host-registered custom effect callback; `decoded_pcm` and `silent` live for this call.
            unsafe {
                cb(
                    decoded_pcm.as_mut_ptr(),
                    decoded_pcm.len() as u32,
                    &mut silent,
                    ud as *const c_void,
                );
            }
        }

        let mut silent_notify: Option<(OdinDecoderEventCallback, usize, i32, usize)> = None;
        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            if let Some(dec) = s.decoders.get_mut(&id) {
                push_ring(&mut dec.pcm_out, &decoded_pcm, MAX_RING_SAMPLES);
                if dec.is_silent != silent {
                    dec.is_silent = silent;
                    if let Some((cb, ud)) = dec.event_cb
                        && (dec.event_filter & (OdinAudioEvents::IsSilentChanged as i32)) != 0
                    {
                        silent_notify =
                            Some((cb, dec.ptr, OdinAudioEvents::IsSilentChanged as i32, ud));
                    }
                }
            }
        }

        if let Some((cb, ptr, mask, ud)) = notify {
            // SAFETY: `cb` is the host-registered decoder event callback; `ptr` is the live decoder handle.
            unsafe { cb(ptr as *mut OdinDecoder, mask, ud as *mut c_void) };
        }
        if let Some((cb, ptr, mask, ud)) = silent_notify {
            // SAFETY: `cb` is the host-registered decoder event callback; `ptr` is the live decoder handle.
            unsafe { cb(ptr as *mut OdinDecoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_pop(
        decoder: *mut OdinDecoder,
        out_samples: *mut f32,
        out_samples_count: u32,
        out_is_silent: *mut bool,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_pop, unsafe extern "C" fn(*mut OdinDecoder, *mut f32, u32, *mut bool) -> OdinError, decoder, out_samples, out_samples_count, out_is_silent);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || (out_samples_count > 0 && out_samples.is_null()) {
            return err(OdinError::ArgumentNull, "decoder or out_samples is null");
        }
        let count = out_samples_count as usize;
        if count > MAX_RING_SAMPLES {
            return err(OdinError::ArgumentTooLarge, "out_samples_count too large");
        }
        if count > 0 {
            let Some(out_bytes) = count.checked_mul(size_of::<f32>()) else {
                return err(OdinError::ArgumentTooLarge, "out_samples_count overflow");
            };
            if !crate::sys::win::writable(out_samples as usize, out_bytes) {
                return err(OdinError::ArgumentOutOfBounds, "out_samples unwritable");
            }
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        // SAFETY: `out_samples` was verified writable for `count <= MAX_RING_SAMPLES` `f32` elements above (or `count == 0`).
        let Some(out) =
            (unsafe { crate::sys::ffi::bounded_slice_mut(out_samples, count, MAX_RING_SAMPLES) })
        else {
            return err(OdinError::ArgumentOutOfBounds, "invalid out_samples slice");
        };
        let avail = dec.pcm_out.len().min(count);
        for slot in &mut out[..avail] {
            *slot = dec.pcm_out.pop_front().unwrap_or(0.0);
        }
        for slot in &mut out[avail..] {
            *slot = 0.0;
        }
        let silent = avail == 0 || dec.is_silent;
        if !out_is_silent.is_null() {
            // SAFETY: `out_is_silent` was verified non-null above.
            unsafe { out_is_silent.write(silent) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_get_stats(
        decoder: *mut OdinDecoder,
        out_stats: *mut OdinDecoderStats,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_get_stats, unsafe extern "C" fn(*mut OdinDecoder, *mut OdinDecoderStats) -> OdinError, decoder, out_stats);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || out_stats.is_null() {
            return err(OdinError::ArgumentNull, "decoder or out_stats is null");
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        // SAFETY: `out_stats` was verified non-null above.
        unsafe { out_stats.write(dec.stats) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_get_active_channels(decoder: *mut OdinDecoder) -> u64 {
        if !active() {
            fwd!(odin_decoder_get_active_channels, unsafe extern "C" fn(*mut OdinDecoder) -> u64, decoder);
            return 0;
        }
        if decoder.is_null() {
            return 0;
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.decoders.get(&id).map_or(0, |d| d.active_channels)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_get_positions(
        decoder: *mut OdinDecoder,
        channel_mask: u64,
        out_positions: *mut OdinPosition,
        out_positions_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_get_positions, unsafe extern "C" fn(*mut OdinDecoder, u64, *mut OdinPosition, *mut u32) -> OdinError, decoder, channel_mask, out_positions, out_positions_length);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || out_positions_length.is_null() {
            return err(OdinError::ArgumentNull, "decoder or out_positions_length is null");
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        let matched: Vec<OdinPosition> = dec
            .positions
            .iter()
            .filter_map(|(&mask, &pos)| ((mask & channel_mask) != 0).then_some(pos))
            .collect();
        // SAFETY: `out_positions_length` was verified non-null above.
        let cap = unsafe { *out_positions_length } as usize;
        if out_positions.is_null() || cap < matched.len() {
            // SAFETY: `out_positions_length` was verified non-null above.
            unsafe { out_positions_length.write(matched.len() as u32) };
            return err(OdinError::ArgumentTooSmall, "positions buffer too small");
        }
        // SAFETY: `out_positions` is non-null with capacity >= `matched.len()` and `out_positions_length` is non-null.
        unsafe {
            std::ptr::copy_nonoverlapping(matched.as_ptr(), out_positions, matched.len());
            out_positions_length.write(matched.len() as u32);
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_is_silent(decoder: *mut OdinDecoder) -> bool {
        if !active() {
            fwd!(odin_decoder_is_silent, unsafe extern "C" fn(*mut OdinDecoder) -> bool, decoder);
            return true;
        }
        if decoder.is_null() {
            return true;
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.decoders.get(&id).is_none_or(|d| d.is_silent)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_set_event_callback(
        decoder: *mut OdinDecoder,
        filter: i32,
        callback: Option<OdinDecoderEventCallback>,
        user_data: *mut c_void,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_set_event_callback, unsafe extern "C" fn(*mut OdinDecoder, i32, Option<OdinDecoderEventCallback>, *mut c_void) -> OdinError, decoder, filter, callback, user_data);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() {
            return err(OdinError::ArgumentNull, "decoder is null");
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        dec.event_filter = filter;
        dec.event_cb = callback.map(|cb| (cb, user_data as usize));
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_decoder_free(decoder: *mut OdinDecoder) {
        if !active() {
            fwd!(odin_decoder_free, unsafe extern "C" fn(*mut OdinDecoder), decoder);
            return;
        }
        if decoder.is_null() {
            return;
        }
        // SAFETY: `decoder` was verified non-null above and created by `odin_decoder_create`.
        let id = unsafe { (*decoder).id };
        let pipe_ptr = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            s.decoders.remove(&id).map(|d| {
                // SAFETY: `d.pipeline_ptr` is owned by `d` and freed below.
                let pipe_id = unsafe { (*(d.pipeline_ptr as *const OdinPipeline)).id };
                s.pipelines.remove(&pipe_id);
                d.pipeline_ptr
            })
        };
        if let Some(pp) = pipe_ptr {
            // SAFETY: `pp` was allocated by `Box::into_raw` in `odin_decoder_create` and removed above.
            drop(unsafe { Box::from_raw(pp as *mut OdinPipeline) });
        }
        // SAFETY: `decoder` was allocated by `Box::into_raw` in `odin_decoder_create`.
        drop(unsafe { Box::from_raw(decoder) });
    }
}

// ---- Encoder (10 exports) ----

fn create_encoder_impl(
    peer_id: u32,
    sample_rate: u32,
    stereo: bool,
    application_voip: bool,
    bitrate_kbps: u32,
    out_encoder: *mut *mut OdinEncoder,
) -> OdinError {
    if out_encoder.is_null() {
        return err(OdinError::ArgumentNull, "out_encoder is null");
    }
    if !(8_000..=192_000).contains(&sample_rate) {
        return err(OdinError::ArgumentOutOfBounds, "sample_rate out of bounds");
    }
    let channels = if stereo { 2 } else { 1 };
    let app = if application_voip {
        rusty_opus::Application::Voip
    } else {
        rusty_opus::Application::Audio
    };
    let opus = rusty_opus::OpusEncoder::new(OPUS_RATE as i32, channels, app)
        .ok()
        .map(|mut e| {
            e.bitrate_bps = (bitrate_kbps.clamp(8, 256) * 1000) as i32;
            Box::new(e)
        });

    let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
    let id = s.alloc_id();
    let pipe_id = s.alloc_id();
    let raw_enc = Box::into_raw(Box::new(OdinEncoder { id }));
    let raw_pipe = Box::into_raw(Box::new(OdinPipeline { id: pipe_id }));
    s.pipelines.insert(pipe_id, PipelineState::new());
    s.encoders.insert(
        id,
        EncoderState {
            ptr: raw_enc as usize,
            pipeline_ptr: raw_pipe as usize,
            peer_id,
            sample_rate,
            channels,
            pcm_acc: VecDeque::new(),
            out_queue: VecDeque::new(),
            positions: BTreeMap::new(),
            is_silent: true,
            event_filter: 0,
            event_cb: None,
            opus,
        },
    );
    // SAFETY: `out_encoder` was verified non-null above.
    unsafe { out_encoder.write(raw_enc) };
    OdinError::Success
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_create(
        peer_id: u32,
        sample_rate: u32,
        stereo: bool,
        out_encoder: *mut *mut OdinEncoder,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_create, unsafe extern "C" fn(u32, u32, bool, *mut *mut OdinEncoder) -> OdinError, peer_id, sample_rate, stereo, out_encoder);
            return OdinError::InitializationFailed;
        }
        create_encoder_impl(peer_id, sample_rate, stereo, true, 32, out_encoder)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_create_ex(
        peer_id: u32,
        sample_rate: u32,
        stereo: bool,
        application_voip: bool,
        bitrate_kbps: u32,
        packet_loss_perc: u32,
        update_position_interval_ms: u64,
        out_encoder: *mut *mut OdinEncoder,
    ) -> OdinError {
        if !active() {
            fwd!(
                odin_encoder_create_ex,
                unsafe extern "C" fn(u32, u32, bool, bool, u32, u32, u64, *mut *mut OdinEncoder) -> OdinError,
                peer_id,
                sample_rate,
                stereo,
                application_voip,
                bitrate_kbps,
                packet_loss_perc,
                update_position_interval_ms,
                out_encoder
            );
            return OdinError::InitializationFailed;
        }
        let _ = (packet_loss_perc, update_position_interval_ms);
        create_encoder_impl(peer_id, sample_rate, stereo, application_voip, bitrate_kbps, out_encoder)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_get_pipeline(encoder: *mut OdinEncoder) -> *const OdinPipeline {
        if !active() {
            fwd!(odin_encoder_get_pipeline, unsafe extern "C" fn(*mut OdinEncoder) -> *const OdinPipeline, encoder);
            return std::ptr::null();
        }
        if encoder.is_null() {
            return std::ptr::null();
        }
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.encoders
            .get(&id)
            .map_or(std::ptr::null(), |e| e.pipeline_ptr as *const OdinPipeline)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_push(
        encoder: *mut OdinEncoder,
        samples: *const f32,
        samples_count: u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_push, unsafe extern "C" fn(*mut OdinEncoder, *const f32, u32) -> OdinError, encoder, samples, samples_count);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() || (samples_count > 0 && samples.is_null()) {
            return err(OdinError::ArgumentNull, "encoder or samples is null");
        }
        if samples_count == 0 {
            return OdinError::Success;
        }
        if samples_count as usize > MAX_RING_SAMPLES {
            return err(OdinError::ArgumentTooLarge, "samples_count too large");
        }
        let Some(byte_len) = (samples_count as usize).checked_mul(std::mem::size_of::<f32>())
        else {
            return err(OdinError::ArgumentTooLarge, "samples_count overflow");
        };
        if !crate::sys::read::readable(samples as usize, byte_len) {
            return err(OdinError::ArgumentNull, "samples unreadable");
        }
        // SAFETY: `samples` was verified non-null and readable for `samples_count * size_of::<f32>()` bytes.
        let mut work = unsafe { std::slice::from_raw_parts(samples, samples_count as usize) }.to_vec();
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };

        let (custom_effects, src_rate, src_ch) = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            // SAFETY: `enc.pipeline_ptr` is owned by `enc` and stays valid for `enc`'s lifetime.
            let pipe_id = unsafe { (*(enc.pipeline_ptr as *const OdinPipeline)).id };
            let mut effs = Vec::new();
            if let Some(pipe) = s.pipelines.get(&pipe_id) {
                for eff in &pipe.effects {
                    if let EffectKind::Custom {
                        callback,
                        user_data,
                    } = eff.kind
                    {
                        effs.push((callback, user_data));
                    }
                }
            }
            (effs, enc.sample_rate, enc.channels)
        };

        let mut silent = rms_dbfs(&work) <= -65.0;
        for (cb, ud) in custom_effects {
            // SAFETY: `cb` is the host-registered custom effect callback; `work` and `silent` live for this call.
            unsafe {
                cb(
                    work.as_mut_ptr(),
                    work.len() as u32,
                    &mut silent,
                    ud as *const c_void,
                );
            }
        }

        let resampled = convert_interleaved_f32(&work, src_rate, src_ch, OPUS_RATE, src_ch);
        let mut notify: Option<(OdinEncoderEventCallback, usize, i32, usize)> = None;

        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            if enc.is_silent != silent {
                enc.is_silent = silent;
                if let Some((cb, ud)) = enc.event_cb
                    && (enc.event_filter & (OdinAudioEvents::IsSilentChanged as i32)) != 0
                {
                    notify = Some((cb, enc.ptr, OdinAudioEvents::IsSilentChanged as i32, ud));
                }
            }
            push_ring(&mut enc.pcm_acc, &resampled, MAX_RING_SAMPLES);
            let frame_len = OPUS_FRAME_SAMPLES * enc.channels;
            let channel_mask: u64 = if enc.positions.is_empty() {
                1
            } else {
                enc.positions.keys().fold(0u64, |acc, &m| acc | m).max(1)
            };
            while enc.pcm_acc.len() >= frame_len {
                let mut frame = Vec::with_capacity(frame_len);
                for _ in 0..frame_len {
                    frame.push(enc.pcm_acc.pop_front().unwrap_or(0.0));
                }
                let mut opus_buf = vec![0u8; 4000];
                let encoded = enc
                    .opus
                    .as_mut()
                    .and_then(|o| o.encode(&frame, OPUS_FRAME_SAMPLES, &mut opus_buf).ok());
                let datagram = if let Some(n) = encoded {
                    pack_v2_audio_datagram(
                        enc.peer_id,
                        channel_mask,
                        enc.channels as u8,
                        &enc.positions,
                        true,
                        &opus_buf[..n],
                    )
                } else {
                    let mut pcm_bytes = Vec::with_capacity(frame.len() * 2);
                    for sample in &frame {
                        let v = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                        pcm_bytes.extend_from_slice(&v.to_le_bytes());
                    }
                    pack_v2_audio_datagram(
                        enc.peer_id,
                        channel_mask,
                        enc.channels as u8,
                        &enc.positions,
                        false,
                        &pcm_bytes,
                    )
                };
                if enc.out_queue.len() >= 64 {
                    enc.out_queue.pop_front();
                }
                enc.out_queue.push_back(datagram);
            }
        }

        if let Some((cb, ptr, mask, ud)) = notify {
            // SAFETY: `cb` is the host-registered encoder event callback; `ptr` is the live encoder handle.
            unsafe { cb(ptr as *mut OdinEncoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_pop(
        encoder: *mut OdinEncoder,
        out_datagram: *mut u8,
        out_datagram_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_pop, unsafe extern "C" fn(*mut OdinEncoder, *mut u8, *mut u32) -> OdinError, encoder, out_datagram, out_datagram_length);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() || out_datagram_length.is_null() {
            return err(OdinError::ArgumentNull, "encoder or out_datagram_length is null");
        }
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(enc) = s.encoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
        };
        let Some(front) = enc.out_queue.front() else {
            // SAFETY: `out_datagram_length` was verified non-null above.
            unsafe { out_datagram_length.write(0) };
            return OdinError::NoData;
        };
        // SAFETY: `out_datagram_length` was verified non-null above.
        let cap = unsafe { *out_datagram_length } as usize;
        if out_datagram.is_null() || cap < front.len() {
            // SAFETY: `out_datagram_length` was verified non-null above.
            unsafe { out_datagram_length.write(front.len() as u32) };
            return err(OdinError::ArgumentTooSmall, "datagram buffer too small");
        }
        if let Some(pkt) = enc.out_queue.pop_front() {
            // SAFETY: `out_datagram` is non-null with capacity >= `pkt.len()` and `out_datagram_length` is non-null.
            unsafe {
                std::ptr::copy_nonoverlapping(pkt.as_ptr(), out_datagram, pkt.len());
                out_datagram_length.write(pkt.len() as u32);
            }
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_set_position(
        encoder: *mut OdinEncoder,
        channel_mask: u64,
        position: *const OdinPosition,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_set_position, unsafe extern "C" fn(*mut OdinEncoder, u64, *const OdinPosition) -> OdinError, encoder, channel_mask, position);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() || position.is_null() {
            return err(OdinError::ArgumentNull, "encoder or position is null");
        }
        // SAFETY: `position` was verified non-null above.
        let pos = unsafe { *position };
        if !pos.x.is_finite() || !pos.y.is_finite() || !pos.z.is_finite() {
            return err(OdinError::ArgumentOutOfBounds, "position contains NaN/Inf");
        }
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };
        let notify = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            if enc.positions.len() >= 32 && !enc.positions.contains_key(&channel_mask) {
                return err(OdinError::AudioPositionLimitReached, "position limit reached");
            }
            enc.positions.insert(channel_mask, pos);
            enc.event_cb.and_then(|(cb, ud)| {
                ((enc.event_filter & (OdinAudioEvents::PositionsChanged as i32)) != 0)
                    .then_some((cb, enc.ptr, OdinAudioEvents::PositionsChanged as i32, ud))
            })
        };
        if let Some((cb, ptr, mask, ud)) = notify {
            // SAFETY: `cb` is the host-registered encoder event callback; `ptr` is the live encoder handle.
            unsafe { cb(ptr as *mut OdinEncoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_clear_position(encoder: *mut OdinEncoder, channel_mask: u64) -> OdinError {
        if !active() {
            fwd!(odin_encoder_clear_position, unsafe extern "C" fn(*mut OdinEncoder, u64) -> OdinError, encoder, channel_mask);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() {
            return err(OdinError::ArgumentNull, "encoder is null");
        }
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };
        let notify = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            let removed = enc.positions.remove(&channel_mask).is_some();
            if removed {
                enc.event_cb.and_then(|(cb, ud)| {
                    ((enc.event_filter & (OdinAudioEvents::PositionsChanged as i32)) != 0)
                        .then_some((cb, enc.ptr, OdinAudioEvents::PositionsChanged as i32, ud))
                })
            } else {
                None
            }
        };
        if let Some((cb, ptr, mask, ud)) = notify {
            // SAFETY: `cb` is the host-registered encoder event callback; `ptr` is the live encoder handle.
            unsafe { cb(ptr as *mut OdinEncoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_is_silent(encoder: *mut OdinEncoder) -> bool {
        if !active() {
            fwd!(odin_encoder_is_silent, unsafe extern "C" fn(*mut OdinEncoder) -> bool, encoder);
            return true;
        }
        if encoder.is_null() {
            return true;
        }
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.encoders.get(&id).is_none_or(|e| e.is_silent)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_set_event_callback(
        encoder: *mut OdinEncoder,
        filter: i32,
        callback: Option<OdinEncoderEventCallback>,
        user_data: *mut c_void,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_set_event_callback, unsafe extern "C" fn(*mut OdinEncoder, i32, Option<OdinEncoderEventCallback>, *mut c_void) -> OdinError, encoder, filter, callback, user_data);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() {
            return err(OdinError::ArgumentNull, "encoder is null");
        }
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(enc) = s.encoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
        };
        enc.event_filter = filter;
        enc.event_cb = callback.map(|cb| (cb, user_data as usize));
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_encoder_free(encoder: *mut OdinEncoder) {
        if !active() {
            fwd!(odin_encoder_free, unsafe extern "C" fn(*mut OdinEncoder), encoder);
            return;
        }
        if encoder.is_null() {
            return;
        }
        // SAFETY: `encoder` was verified non-null above and created by `odin_encoder_create(_ex)`.
        let id = unsafe { (*encoder).id };
        let pipe_ptr = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            s.encoders.remove(&id).map(|e| {
                // SAFETY: `e.pipeline_ptr` is owned by `e` and freed below.
                let pipe_id = unsafe { (*(e.pipeline_ptr as *const OdinPipeline)).id };
                s.pipelines.remove(&pipe_id);
                e.pipeline_ptr
            })
        };
        if let Some(pp) = pipe_ptr {
            // SAFETY: `pp` was allocated by `Box::into_raw` in `create_encoder_impl` and removed above.
            drop(unsafe { Box::from_raw(pp as *mut OdinPipeline) });
        }
        // SAFETY: `encoder` was allocated by `Box::into_raw` in `create_encoder_impl`.
        drop(unsafe { Box::from_raw(encoder) });
    }
}
