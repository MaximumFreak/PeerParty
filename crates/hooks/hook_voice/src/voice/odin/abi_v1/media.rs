//! Media stream, audio, resampler, access key, and token generator exports for ODIN Voice 1.x.

use std::collections::VecDeque;
use std::ffi::c_char;

use peerparty_hook_rt::util::json;

use crate::net;
use crate::voice::{self, Frame};

use super::super::state::{
    MAX_RING_SAMPLES, access_key_id, access_key_public, access_key_secret, convert_interleaved_f32,
    f32_to_i16, generate_access_key, rms_dbfs, sign_local_jwt, write_c_string,
};
use super::super::x64::{active, real};
use super::types::{
    ERR_BUFFER_TOO_SMALL, ERR_INVALID_ARGUMENT, ERR_INVALID_HANDLE, ERR_NOT_INITIALIZED,
    MAX_MIX_STREAMS, MAX_RESAMPLERS, MAX_STREAMS, MediaStream, OK, OdinAudioStreamConfig,
    OdinAudioStreamStats, OdinMediaStreamHandle, OdinMediaStreamType, OdinResamplerHandle,
    OdinReturnCode, OdinRoomHandle, OdinTokenAudience, OdinTokenGenerator, OdinTokenOptions,
    ResamplerState,
};
use super::{STATE, read_cstr};

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_stream_create(config: OdinAudioStreamConfig) -> OdinMediaStreamHandle {
        if !active() {
            fwd!(odin_audio_stream_create, unsafe extern "C" fn(OdinAudioStreamConfig) -> OdinMediaStreamHandle, config);
            return 0;
        }
        if !(8_000..=192_000).contains(&config.sample_rate) || !(1..=2).contains(&config.channel_count) {
            return 0;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.ref_count == 0 || s.streams.len() >= MAX_STREAMS {
            return 0;
        }
        let handle = s.next_stream;
        s.next_stream = s.next_stream.wrapping_add(1).max(1);
        let mid = s.next_media_id;
        s.next_media_id = s.next_media_id.wrapping_add(1).max(1);
        s.streams.insert(
            handle,
            MediaStream {
                media_id: mid,
                peer_id: 0,
                room_handle: None,
                is_input: true,
                sample_rate: config.sample_rate,
                channel_count: config.channel_count,
                ring: VecDeque::new(),
                stats: OdinAudioStreamStats::default(),
                active: false,
            },
        );
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_video_stream_create() -> OdinMediaStreamHandle {
        if !active() {
            fwd!(odin_video_stream_create, unsafe extern "C" fn() -> OdinMediaStreamHandle, );
        }
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_media_stream_destroy(stream: OdinMediaStreamHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_media_stream_destroy, unsafe extern "C" fn(OdinMediaStreamHandle) -> OdinReturnCode, stream);
            return ERR_NOT_INITIALIZED;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.streams.remove(&stream).is_some() {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_media_stream_media_id(stream: OdinMediaStreamHandle, out_media_id: *mut u16) -> OdinReturnCode {
        if !active() {
            fwd!(odin_media_stream_media_id, unsafe extern "C" fn(OdinMediaStreamHandle, *mut u16) -> OdinReturnCode, stream, out_media_id);
            return ERR_NOT_INITIALIZED;
        }
        if out_media_id.is_null()
            || !out_media_id.is_aligned()
            || !crate::sys::win::writable(out_media_id as usize, std::mem::size_of::<u16>())
        {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        // SAFETY: `out_media_id` was verified non-null, aligned, and writable for `size_of::<u16>()` bytes above.
        unsafe { out_media_id.write(st.media_id) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_media_stream_peer_id(stream: OdinMediaStreamHandle, out_peer_id: *mut u64) -> OdinReturnCode {
        if !active() {
            fwd!(odin_media_stream_peer_id, unsafe extern "C" fn(OdinMediaStreamHandle, *mut u64) -> OdinReturnCode, stream, out_peer_id);
            return ERR_NOT_INITIALIZED;
        }
        if out_peer_id.is_null()
            || !out_peer_id.is_aligned()
            || !crate::sys::win::writable(out_peer_id as usize, std::mem::size_of::<u64>())
        {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        // SAFETY: `out_peer_id` was verified non-null, aligned, and writable for `size_of::<u64>()` bytes above.
        unsafe { out_peer_id.write(st.peer_id) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_media_stream_type(stream: OdinMediaStreamHandle) -> OdinMediaStreamType {
        if !active() {
            fwd!(odin_media_stream_type, unsafe extern "C" fn(OdinMediaStreamHandle) -> OdinMediaStreamType, stream);
            return OdinMediaStreamType::Invalid;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.streams.contains_key(&stream) {
            OdinMediaStreamType::Audio
        } else {
            OdinMediaStreamType::Invalid
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_push_data(stream: OdinMediaStreamHandle, buf: *const f32, buf_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_push_data, unsafe extern "C" fn(OdinMediaStreamHandle, *const f32, usize) -> OdinReturnCode, stream, buf, buf_len);
            return ERR_NOT_INITIALIZED;
        }
        if buf_len == 0 {
            return OK;
        }
        let Some(byte_len) = buf_len.checked_mul(std::mem::size_of::<f32>()) else {
            return ERR_INVALID_ARGUMENT;
        };
        if buf.is_null()
            || buf_len > MAX_RING_SAMPLES
            || !buf.is_aligned()
            || !crate::sys::read::readable(buf as usize, byte_len)
        {
            return ERR_INVALID_ARGUMENT;
        }
        // SAFETY: `buf` is non-null, aligned, readable for `byte_len`, and `buf_len <= MAX_RING_SAMPLES`.
        let samples = unsafe { std::slice::from_raw_parts(buf, buf_len) };
        let send_info = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(st) = s.streams.get_mut(&stream) else {
                return ERR_INVALID_HANDLE;
            };
            if !st.is_input {
                return ERR_INVALID_ARGUMENT;
            }
            let rate = st.sample_rate;
            let ch = u32::from(st.channel_count);
            let speaking = rms_dbfs(samples) > -65.0;
            st.active = speaking;
            let room_handle = st.room_handle;
            room_handle.and_then(|rh| {
                let r = s.rooms.get_mut(&rh)?;
                if !r.joined {
                    return None;
                }
                r.stats.udp_tx_datagrams = r.stats.udp_tx_datagrams.saturating_add(1);
                r.stats.udp_tx_bytes = r.stats.udp_tx_bytes.saturating_add((buf_len * 2) as u64);
                Some((r.voice_room.clone(), rate, ch))
            })
        };
        if let (Some(lan), Some((vr, rate, ch))) = (net::lan(), send_info) {
            let frame = Frame {
                rate,
                channels: ch,
                samples: f32_to_i16(samples),
            };
            voice::send_audio(lan, &vr, &frame);
        }
        OK
    }
}

fn read_ring_into(ring: &mut VecDeque<f32>, out: &mut [f32]) -> usize {
    let n = ring.len().min(out.len());
    if n > 0 {
        let (s1, s2) = ring.as_slices();
        let c1 = s1.len().min(n);
        out[..c1].copy_from_slice(&s1[..c1]);
        let c2 = n - c1;
        if c2 > 0 {
            out[c1..n].copy_from_slice(&s2[..c2]);
        }
        ring.drain(..n);
    }
    out[n..].fill(0.0);
    n
}

fn mix_ring_into(ring: &mut VecDeque<f32>, out: &mut [f32]) -> usize {
    let n = ring.len().min(out.len());
    if n > 0 {
        let (s1, s2) = ring.as_slices();
        let c1 = s1.len().min(n);
        for (slot, &sample) in out[..c1].iter_mut().zip(&s1[..c1]) {
            *slot = (*slot + sample).clamp(-1.0, 1.0);
        }
        let c2 = n - c1;
        if c2 > 0 {
            for (slot, &sample) in out[c1..n].iter_mut().zip(&s2[..c2]) {
                *slot = (*slot + sample).clamp(-1.0, 1.0);
            }
        }
        ring.drain(..n);
    }
    n
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_read_data(stream: OdinMediaStreamHandle, out_buffer: *mut f32, out_buffer_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_read_data, unsafe extern "C" fn(OdinMediaStreamHandle, *mut f32, usize) -> OdinReturnCode, stream, out_buffer, out_buffer_len);
            return ERR_NOT_INITIALIZED;
        }
        if out_buffer_len == 0 {
            return 0;
        }
        let Some(out_bytes) = out_buffer_len.checked_mul(size_of::<f32>()) else {
            return ERR_INVALID_ARGUMENT;
        };
        if out_buffer_len > MAX_RING_SAMPLES
            || !crate::sys::win::writable(out_buffer as usize, out_bytes)
        {
            return ERR_INVALID_ARGUMENT;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get_mut(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        // SAFETY: `out_buffer` was verified writable for `out_buffer_len <= MAX_RING_SAMPLES` `f32` elements above.
        let Some(out) = (unsafe {
            crate::sys::ffi::bounded_slice_mut(out_buffer, out_buffer_len, MAX_RING_SAMPLES)
        }) else {
            return ERR_INVALID_ARGUMENT;
        };
        read_ring_into(&mut st.ring, out) as OdinReturnCode
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_reset(stream: OdinMediaStreamHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_reset, unsafe extern "C" fn(OdinMediaStreamHandle) -> OdinReturnCode, stream);
            return ERR_NOT_INITIALIZED;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get_mut(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        st.ring.clear();
        st.active = false;
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_stats(stream: OdinMediaStreamHandle, stats: *mut OdinAudioStreamStats) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_stats, unsafe extern "C" fn(OdinMediaStreamHandle, *mut OdinAudioStreamStats) -> OdinReturnCode, stream, stats);
            return ERR_NOT_INITIALIZED;
        }
        if stats.is_null()
            || !stats.is_aligned()
            || !crate::sys::win::writable(stats as usize, std::mem::size_of::<OdinAudioStreamStats>())
        {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        // SAFETY: `stats` was verified non-null, aligned, and writable for `size_of::<OdinAudioStreamStats>()` bytes above.
        unsafe { stats.write(st.stats) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_mix_streams(
        room: OdinRoomHandle,
        streams: *const OdinMediaStreamHandle,
        stream_count: usize,
        out_buffer: *mut f32,
        out_buffer_len: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_audio_mix_streams,
                unsafe extern "C" fn(OdinRoomHandle, *const OdinMediaStreamHandle, usize, *mut f32, usize) -> OdinReturnCode,
                room,
                streams,
                stream_count,
                out_buffer,
                out_buffer_len
            );
            return ERR_NOT_INITIALIZED;
        }
        let _ = room;
        if out_buffer_len == 0 {
            return 0;
        }
        let Some(out_bytes) = out_buffer_len.checked_mul(size_of::<f32>()) else {
            return ERR_INVALID_ARGUMENT;
        };
        if out_buffer_len > MAX_RING_SAMPLES
            || !crate::sys::win::writable(out_buffer as usize, out_bytes)
        {
            return ERR_INVALID_ARGUMENT;
        }
        // SAFETY: `out_buffer` was verified writable for `out_buffer_len <= MAX_RING_SAMPLES` `f32` elements above.
        let Some(out) = (unsafe {
            crate::sys::ffi::bounded_slice_mut(out_buffer, out_buffer_len, MAX_RING_SAMPLES)
        }) else {
            return ERR_INVALID_ARGUMENT;
        };
        if stream_count == 0 {
            out.fill(0.0);
            return 0;
        }
        let Some(streams_bytes) = stream_count.checked_mul(size_of::<OdinMediaStreamHandle>())
        else {
            return ERR_INVALID_ARGUMENT;
        };
        if stream_count > MAX_MIX_STREAMS
            || !crate::sys::read::readable(streams as usize, streams_bytes)
        {
            return ERR_INVALID_ARGUMENT;
        }
        // SAFETY: `streams` was verified readable for `stream_count <= MAX_MIX_STREAMS` handles above.
        let Some(handles) =
            (unsafe { crate::sys::ffi::bounded_slice(streams, stream_count, MAX_MIX_STREAMS) })
        else {
            return ERR_INVALID_ARGUMENT;
        };
        out.fill(0.0);
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let mut max_read = 0usize;
        for &h in handles {
            if let Some(st) = s.streams.get_mut(&h) {
                let n = mix_ring_into(&mut st.ring, out);
                if n > max_read {
                    max_read = n;
                }
            }
        }
        max_read as OdinReturnCode
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_process_reverse(room: OdinRoomHandle, buffer: *mut f32, buffer_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_process_reverse, unsafe extern "C" fn(OdinRoomHandle, *mut f32, usize) -> OdinReturnCode, room, buffer, buffer_len);
            return ERR_NOT_INITIALIZED;
        }
        let _ = (buffer, buffer_len);
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.rooms.contains_key(&room) {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_audio_set_stream_delay(room: OdinRoomHandle, delay_ms: u64) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_set_stream_delay, unsafe extern "C" fn(OdinRoomHandle, u64) -> OdinReturnCode, room, delay_ms);
            return ERR_NOT_INITIALIZED;
        }
        let _ = delay_ms;
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.rooms.contains_key(&room) {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_resampler_create(from_rate: u32, to_rate: u32, channel_count: u16) -> OdinResamplerHandle {
        if !active() {
            fwd!(odin_resampler_create, unsafe extern "C" fn(u32, u32, u16) -> OdinResamplerHandle, from_rate, to_rate, channel_count);
            return 0;
        }
        if !(8_000..=192_000).contains(&from_rate) || !(8_000..=192_000).contains(&to_rate) || !(1..=2).contains(&channel_count) {
            return 0;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.resamplers.len() >= MAX_RESAMPLERS {
            return 0;
        }
        let handle = s.next_resampler;
        s.next_resampler = s.next_resampler.wrapping_add(1).max(1);
        s.resamplers.insert(
            handle,
            ResamplerState {
                from_rate,
                to_rate,
                channels: usize::from(channel_count),
            },
        );
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_resampler_process(
        resampler: OdinResamplerHandle,
        input: *const f32,
        input_len: usize,
        output: *mut f32,
        output_capacity: *mut usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_resampler_process,
                unsafe extern "C" fn(OdinResamplerHandle, *const f32, usize, *mut f32, *mut usize) -> OdinReturnCode,
                resampler,
                input,
                input_len,
                output,
                output_capacity
            );
            return ERR_NOT_INITIALIZED;
        }
        if output_capacity.is_null()
            || !output_capacity.is_aligned()
            || !crate::sys::win::writable(output_capacity as usize, size_of::<usize>())
        {
            return ERR_INVALID_ARGUMENT;
        }
        let in_slice = if input_len == 0 {
            &[]
        } else {
            let Some(in_bytes) = input_len.checked_mul(size_of::<f32>()) else {
                return ERR_INVALID_ARGUMENT;
            };
            if input_len > MAX_RING_SAMPLES
                || !crate::sys::read::readable(input as usize, in_bytes)
            {
                return ERR_INVALID_ARGUMENT;
            }
            // SAFETY: `input` was verified readable for `input_len <= MAX_RING_SAMPLES` `f32` elements above.
            let Some(s) =
                (unsafe { crate::sys::ffi::bounded_slice(input, input_len, MAX_RING_SAMPLES) })
            else {
                return ERR_INVALID_ARGUMENT;
            };
            s
        };
        let cfg = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(r) = s.resamplers.get(&resampler) else {
                return ERR_INVALID_HANDLE;
            };
            (r.from_rate, r.to_rate, r.channels)
        };
        let resampled = convert_interleaved_f32(in_slice, cfg.0, cfg.2, cfg.1, cfg.2);
        let Some(out_bytes) = resampled.len().checked_mul(size_of::<f32>()) else {
            return ERR_INVALID_ARGUMENT;
        };
        // SAFETY: `output_capacity` was verified non-null, aligned, and writable above.
        let cap = unsafe { *output_capacity };
        if output.is_null() || cap < resampled.len() {
            // SAFETY: `output_capacity` was verified non-null, aligned, and writable above.
            unsafe { output_capacity.write(resampled.len()) };
            return ERR_BUFFER_TOO_SMALL;
        }
        if !output.is_aligned()
            || (out_bytes > 0 && !crate::sys::win::writable(output as usize, out_bytes))
        {
            return ERR_INVALID_ARGUMENT;
        }
        // SAFETY: `output` is non-null, aligned, and verified writable for `out_bytes`
        // bytes, and `output_capacity` is non-null, aligned, and writable.
        unsafe {
            if !resampled.is_empty() {
                std::ptr::copy_nonoverlapping(resampled.as_ptr(), output, resampled.len());
            }
            output_capacity.write(resampled.len());
        }
        resampled.len() as OdinReturnCode
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_resampler_destroy(resampler: OdinResamplerHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_resampler_destroy, unsafe extern "C" fn(OdinResamplerHandle) -> OdinReturnCode, resampler);
            return ERR_NOT_INITIALIZED;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.resamplers.remove(&resampler).is_some() {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_access_key_generate(buf: *mut c_char, buf_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_generate, unsafe extern "C" fn(*mut c_char, usize) -> OdinReturnCode, buf, buf_len);
            return ERR_NOT_INITIALIZED;
        }
        let key = generate_access_key();
        match write_c_string(&key, buf as *mut u8, buf_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_access_key_id(access_key: *const c_char, out_key_id: *mut c_char, out_key_id_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_id, unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> OdinReturnCode, access_key, out_key_id, out_key_id_len);
            return ERR_NOT_INITIALIZED;
        }
        // SAFETY: `access_key` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let Some(key) = (unsafe { read_cstr(access_key) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let kid = access_key_id(&key);
        match write_c_string(&kid, out_key_id as *mut u8, out_key_id_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_access_key_public_key(access_key: *const c_char, out_public_key: *mut c_char, out_public_key_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_public_key, unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> OdinReturnCode, access_key, out_public_key, out_public_key_len);
            return ERR_NOT_INITIALIZED;
        }
        // SAFETY: `access_key` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let Some(key) = (unsafe { read_cstr(access_key) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let pk = access_key_public(&key);
        match write_c_string(&pk, out_public_key as *mut u8, out_public_key_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_access_key_secret_key(access_key: *const c_char, out_secret_key: *mut c_char, out_secret_key_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_secret_key, unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> OdinReturnCode, access_key, out_secret_key, out_secret_key_len);
            return ERR_NOT_INITIALIZED;
        }
        // SAFETY: `access_key` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let Some(key) = (unsafe { read_cstr(access_key) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let sk = access_key_secret(&key);
        match write_c_string(&sk, out_secret_key as *mut u8, out_secret_key_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_create(access_key: *const c_char) -> *mut OdinTokenGenerator {
        if !active() {
            fwd!(odin_token_generator_create, unsafe extern "C" fn(*const c_char) -> *mut OdinTokenGenerator, access_key);
            return std::ptr::null_mut();
        }
        // SAFETY: `access_key` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let key = unsafe { read_cstr(access_key) }
            .filter(|s| !s.is_empty())
            .unwrap_or_else(generate_access_key);
        Box::into_raw(Box::new(OdinTokenGenerator { access_key: key }))
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_destroy(generator: *mut OdinTokenGenerator) {
        if !active() {
            fwd!(odin_token_generator_destroy, unsafe extern "C" fn(*mut OdinTokenGenerator), generator);
            return;
        }
        if !generator.is_null() {
            // SAFETY: `generator` was returned by `odin_token_generator_create` and is non-null.
            drop(unsafe { Box::from_raw(generator) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_create_token(
        generator: *mut OdinTokenGenerator,
        room_id: *const c_char,
        user_id: *const c_char,
        out_token: *mut c_char,
        out_token_len: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_token_generator_create_token,
                unsafe extern "C" fn(*mut OdinTokenGenerator, *const c_char, *const c_char, *mut c_char, usize) -> OdinReturnCode,
                generator,
                room_id,
                user_id,
                out_token,
                out_token_len
            );
            return ERR_NOT_INITIALIZED;
        }
        // SAFETY: Forwarding pointers unchanged to `odin_token_generator_create_token_ex`, which validates every pointer.
        unsafe {
            odin_token_generator_create_token_ex(
                generator,
                room_id,
                user_id,
                std::ptr::null(),
                out_token,
                out_token_len,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_create_token_ex(
        generator: *mut OdinTokenGenerator,
        room_id: *const c_char,
        user_id: *const c_char,
        options: *const OdinTokenOptions,
        out_token: *mut c_char,
        out_token_len: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_token_generator_create_token_ex,
                unsafe extern "C" fn(*mut OdinTokenGenerator, *const c_char, *const c_char, *const OdinTokenOptions, *mut c_char, usize) -> OdinReturnCode,
                generator,
                room_id,
                user_id,
                options,
                out_token,
                out_token_len
            );
            return ERR_NOT_INITIALIZED;
        }
        if generator.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        // SAFETY: `room_id` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let Some(rid) = (unsafe { read_cstr(room_id) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        // SAFETY: `user_id` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let uid = unsafe { read_cstr(user_id) }.unwrap_or_default();
        let mut pairs = Vec::with_capacity(if options.is_null() { 2 } else { 5 });
        pairs.push(("rid", json::Json::str(rid)));
        pairs.push(("uid", json::Json::str(uid)));
        if !options.is_null() {
            if !crate::sys::read::readable(options as usize, std::mem::size_of::<OdinTokenOptions>())
            {
                return ERR_INVALID_ARGUMENT;
            }
            // SAFETY: `options` was verified non-null and readable for `size_of::<OdinTokenOptions>()` bytes.
            let opt = unsafe { options.read_unaligned() };
            // SAFETY: `opt.customer` is a host-provided C string or null; `read_cstr` checks null and bounds.
            if let Some(c) = unsafe { read_cstr(opt.customer) }
                && !c.is_empty()
            {
                pairs.push(("cid", json::Json::str(c)));
            }
            let aud = match opt.audience {
                OdinTokenAudience::Gateway => Some("gateway"),
                OdinTokenAudience::Sfu => Some("sfu"),
                OdinTokenAudience::None => None,
            };
            if let Some(a) = aud {
                pairs.push(("aud", json::Json::str(a)));
            }
            if opt.lifetime > 0 {
                pairs.push(("exp", json::Json::u64(opt.lifetime)));
            }
        }
        let payload = json::Json::obj(pairs).to_string();
        // SAFETY: `generator` was verified non-null above and created by `odin_token_generator_create`.
        let key = unsafe { &(*generator).access_key };
        let jwt = sign_local_jwt(key, &payload);
        match write_c_string(&jwt, out_token as *mut u8, out_token_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped_ring() -> VecDeque<f32> {
        let mut ring = VecDeque::with_capacity(4);
        ring.push_back(99.0);
        ring.push_back(99.0);
        ring.pop_front();
        ring.pop_front();
        for v in [0.25, 0.75, -0.5, -0.8] {
            ring.push_back(v);
        }
        let (s1, s2) = ring.as_slices();
        assert!(!s1.is_empty() && !s2.is_empty());
        ring
    }

    #[test]
    fn read_ring_into_handles_wrap_around_and_zero_pads() {
        let mut ring = wrapped_ring();
        let mut out = [9.0f32; 6];
        let n = read_ring_into(&mut ring, &mut out);
        assert_eq!(n, 4);
        assert_eq!(out, [0.25, 0.75, -0.5, -0.8, 0.0, 0.0]);
        assert!(ring.is_empty());
    }

    #[test]
    fn mix_ring_into_handles_wrap_around_and_clamps() {
        let mut ring = wrapped_ring();
        let mut out = [0.5f32, 0.5, -0.25, -0.5, 0.1];
        let n = mix_ring_into(&mut ring, &mut out);
        assert_eq!(n, 4);
        assert_eq!(out, [0.75, 1.0, -0.75, -1.0, 0.1]);
        assert!(ring.is_empty());
    }
}
