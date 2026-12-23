//! Call and CallInfoHandle FFI implementations.

#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use std::ffi::c_void;

use crate::sys::ffi::ffi_fn;

use super::super::abi::{
    CallOnParticipantChanged, CallOnSpeakingStatusChanged, CallOnStatusChanged,
    CallOnVoiceStateChanged, CallbackBox, Discord_Call, Discord_CallInfoHandle, Discord_FreeFn,
    Discord_UInt64Span, Discord_VADThresholdSettings, Discord_VoiceStateHandle, alloc_span_raw,
};
use super::super::state::{
    CallHandleData, CallInfoData, VadThresholdData, VoiceStateData, my_social_user_id,
};
use super::{box_opaque, drop_opaque, ref_opaque, write_handle};

// ============================================================================
// Call & CallInfoHandle
// ============================================================================

fn call_ref<'a>(h: *mut Discord_Call) -> Option<&'a CallHandleData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_Call` pointers validated non-null.
        unsafe { ref_opaque::<CallHandleData>((*h).opaque[0]) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_Drop(h: *mut Discord_Call) {
        if !h.is_null() {
            // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_Call` slot.
            unsafe {
                drop_opaque::<CallHandleData>(&mut (*h).opaque[0]);
                (*h).opaque[1] = std::ptr::null_mut();
                (*h).opaque[2] = std::ptr::null_mut();
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_Clone(dst: *mut Discord_Call, src: *mut Discord_Call) {
        if dst.is_null() {
            return;
        }
        let cloned = call_ref(src)
            .map(|c| box_opaque(c.clone()))
            .unwrap_or(std::ptr::null_mut());
        // SAFETY: Caller guarantees non-null `dst` points to a writable `Discord_Call` slot.
        unsafe { (*dst).opaque = [cloned, std::ptr::null_mut(), std::ptr::null_mut()] };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetAudioMode(h: *mut Discord_Call) -> i32 {
        call_ref(h).map_or(0, |c| c.0.lock().audio_mode)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetChannelId(h: *mut Discord_Call) -> u64 {
        call_ref(h).map_or(0, |c| c.0.lock().channel_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetGuildId(h: *mut Discord_Call) -> u64 {
        call_ref(h).map_or(0, |c| c.0.lock().guild_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetLocalMute(h: *mut Discord_Call, user_id: u64) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().local_mutes.get(&user_id).copied().unwrap_or(false))
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetParticipants(
        h: *mut Discord_Call,
        out: *mut Discord_UInt64Span,
    ) {
        if out.is_null() {
            return;
        }
        let ids = call_ref(h).map(|c| c.0.lock().participants.clone()).unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        // SAFETY: Caller guarantees non-null `out` is valid for writes.
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetParticipantVolume(
        h: *mut Discord_Call,
        user_id: u64,
    ) -> f32 {
        call_ref(h).map_or(100.0, |c| {
            c.0.lock()
                .participant_volumes
                .get(&user_id)
                .copied()
                .unwrap_or(100.0)
        })
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetPTTActive(h: *mut Discord_Call) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().ptt_active)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetPTTReleaseDelay(h: *mut Discord_Call) -> u32 {
        call_ref(h).map_or(20, |c| c.0.lock().ptt_release_delay)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetSelfDeaf(h: *mut Discord_Call) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().self_deaf)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetSelfMute(h: *mut Discord_Call) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().self_mute)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetStatus(h: *mut Discord_Call) -> i32 {
        call_ref(h).map_or(0, |c| c.0.lock().status)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetVADThreshold(
        h: *mut Discord_Call,
        out: *mut Discord_VADThresholdSettings,
    ) {
        let data = call_ref(h).map_or_else(VadThresholdData::default, |c| {
            let g = c.0.lock();
            VadThresholdData {
                threshold: g.vad_threshold,
                automatic: g.vad_automatic,
            }
        });
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_VADThresholdSettings` slot.
        unsafe { write_handle(out, data, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetVoiceStateHandle(
        h: *mut Discord_Call,
        user_id: u64,
        out: *mut Discord_VoiceStateHandle,
    ) -> bool {
        let Some(c) = call_ref(h) else { return false };
        let g = c.0.lock();
        if !g.participants.contains(&user_id) {
            return false;
        }
        let vs = VoiceStateData {
            self_deaf: user_id == my_social_user_id() && g.self_deaf,
            self_mute: user_id == my_social_user_id() && g.self_mute,
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_VoiceStateHandle` slot.
        unsafe { write_handle(out, vs, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetAudioMode(h: *mut Discord_Call, mode: i32) {
        if let Some(c) = call_ref(h) {
            c.0.lock().audio_mode = mode;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetLocalMute(
        h: *mut Discord_Call,
        user_id: u64,
        mute: bool,
    ) {
        if let Some(c) = call_ref(h) {
            c.0.lock().local_mutes.insert(user_id, mute);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetParticipantVolume(
        h: *mut Discord_Call,
        user_id: u64,
        vol: f32,
    ) {
        if let Some(c) = call_ref(h) {
            c.0.lock().participant_volumes.insert(user_id, vol);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetPTTActive(h: *mut Discord_Call, active: bool) {
        if let Some(c) = call_ref(h) {
            c.0.lock().ptt_active = active;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetPTTReleaseDelay(h: *mut Discord_Call, ms: u32) {
        if let Some(c) = call_ref(h) {
            c.0.lock().ptt_release_delay = ms;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetSelfDeaf(h: *mut Discord_Call, deaf: bool) {
        if let Some(c) = call_ref(h) {
            c.0.lock().self_deaf = deaf;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetSelfMute(h: *mut Discord_Call, mute: bool) {
        if let Some(c) = call_ref(h) {
            c.0.lock().self_mute = mute;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetVADThreshold(
        h: *mut Discord_Call,
        automatic: bool,
        threshold: f32,
    ) {
        if let Some(c) = call_ref(h) {
            let mut g = c.0.lock();
            g.vad_automatic = automatic;
            g.vad_threshold = threshold;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetOnVoiceStateChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnVoiceStateChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_voice_state.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetParticipantChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnParticipantChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_participant.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetSpeakingStatusChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnSpeakingStatusChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_speaking.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetStatusChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnStatusChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_status.replace(boxed));
    }
}

impl_lifecycle!(
    Discord_CallInfoHandle,
    CallInfoData,
    drop = Discord_CallInfoHandle_Drop,
    clone = Discord_CallInfoHandle_Clone
);

fn call_info_ref<'a>(h: *mut Discord_CallInfoHandle) -> Option<&'a CallInfoData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_CallInfoHandle` pointers validated non-null.
        unsafe { ref_opaque::<CallInfoData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_ChannelId(
        h: *mut Discord_CallInfoHandle,
    ) -> u64 {
        call_info_ref(h).map_or(0, |d| d.channel_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_GuildId(h: *mut Discord_CallInfoHandle) -> u64 {
        call_info_ref(h).map_or(0, |d| d.guild_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_GetParticipants(
        h: *mut Discord_CallInfoHandle,
        out: *mut Discord_UInt64Span,
    ) {
        if out.is_null() {
            return;
        }
        let ids = call_info_ref(h)
            .map(|d| d.participants.clone())
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        // SAFETY: Caller guarantees non-null `out` is valid for writes.
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_GetVoiceStateHandle(
        h: *mut Discord_CallInfoHandle,
        user_id: u64,
        out: *mut Discord_VoiceStateHandle,
    ) -> bool {
        let Some(d) = call_info_ref(h) else {
            return false;
        };
        let Some(vs) = d.voice_states.get(&user_id) else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_VoiceStateHandle` slot.
        unsafe { write_handle(out, vs.clone(), |dst, p| dst.opaque = p) };
        true
    }
}
