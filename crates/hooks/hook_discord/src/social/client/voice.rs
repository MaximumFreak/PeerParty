#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use super::*;

// ============================================================================
// Voice / Calls & Audio Devices
// ============================================================================

pub(super) fn start_call_impl(
    client: *mut Discord_Client,
    channel_id: u64,
    out: *mut Discord_Call,
) -> bool {
    let Some(state) = client_state(client) else {
        return false;
    };
    let mut st = lock_social(&state, "discord.social.call");
    let call = if let Some(existing) = st.calls.get(&channel_id) {
        Arc::clone(existing)
    } else {
        let participants = st
            .lobbies
            .get(&channel_id)
            .map(|l| l.members.iter().map(|m| m.id).collect())
            .unwrap_or_else(|| vec![my_social_user_id()]);
        let c = Arc::new(Mutex::new(
            "discord.social.call_inner",
            CallInner::new(channel_id, participants),
        ));
        st.calls.insert(channel_id, Arc::clone(&c));
        c
    };
    if !out.is_null() {
        // SAFETY: `out` was checked non-null and is valid for writing a `Discord_Call`.
        unsafe {
            (*out).opaque = [
                box_opaque(CallHandleData(call)),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ];
        }
    }
    true
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_StartCall(
        client: *mut Discord_Client,
        channel_id: u64,
        out: *mut Discord_Call,
    ) -> bool {
        start_call_impl(client, channel_id, out)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_StartCallWithAudioCallbacks(
        client: *mut Discord_Client,
        lobby_id: u64,
        _received_cb: UserAudioReceivedCb,
        received_free: Discord_FreeFn,
        received_ud: *mut c_void,
        _captured_cb: UserAudioCapturedCb,
        captured_free: Discord_FreeFn,
        captured_ud: *mut c_void,
        out: *mut Discord_Call,
    ) -> bool {
        let _r = CallbackBox::new(_received_cb, received_free, received_ud);
        let _c = CallbackBox::new(_captured_cb, captured_free, captured_ud);
        start_call_impl(client, lobby_id, out)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_EndCall(
        client: *mut Discord_Client,
        channel_id: u64,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let _removed = {
                let mut st = lock_social(&state, "discord.social.call");
                let removed = st.calls.remove(&channel_id);
                if let Some(call) = &removed {
                    call.lock().status = CALL_STATUS_DISCONNECTED;
                }
                st.push_cb(move || {
                    if let Some(f) = boxed.func {
                        // SAFETY: `f` is the caller-supplied C callback invoked with its paired `user_data`.
                        unsafe { f(boxed.user_data()) };
                    }
                });
                removed
            };
        } else if let Some(f) = boxed.func {
            // SAFETY: `f` is the caller-supplied C callback invoked with its paired `user_data`.
            unsafe { f(boxed.user_data()) };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_EndCalls(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let _removed: Vec<_> = {
                let mut st = lock_social(&state, "discord.social.call");
                let removed: Vec<_> = st.calls.drain().map(|(_, c)| c).collect();
                for call in &removed {
                    call.lock().status = CALL_STATUS_DISCONNECTED;
                }
                st.push_cb(move || {
                    if let Some(f) = boxed.func {
                        // SAFETY: `f` is the caller-supplied C callback invoked with its paired `user_data`.
                        unsafe { f(boxed.user_data()) };
                    }
                });
                removed
            };
        } else if let Some(f) = boxed.func {
            // SAFETY: `f` is the caller-supplied C callback invoked with its paired `user_data`.
            unsafe { f(boxed.user_data()) };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCall(
        client: *mut Discord_Client,
        channel_id: u64,
        out: *mut Discord_Call,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let st = lock_social(&state, "discord.social.call");
        let Some(call) = st.calls.get(&channel_id) else {
            return false;
        };
        if !out.is_null() {
            // SAFETY: `out` was checked non-null and is valid for writing a `Discord_Call`.
            unsafe {
                (*out).opaque = [
                    box_opaque(CallHandleData(Arc::clone(call))),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ];
            }
        }
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCalls(
        client: *mut Discord_Client,
        out: *mut Discord_CallSpan,
    ) {
        if out.is_null() {
            return;
        }
        let handles: Vec<Discord_Call> = client_state(client)
            .map(|s| {
                let st = lock_social(&s, "discord.social.calls");
                st.calls
                    .values()
                    .map(|c| Discord_Call {
                        opaque: [
                            box_opaque(CallHandleData(Arc::clone(c))),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                        ],
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&handles);
        // SAFETY: `out` was checked non-null and is valid for writing a `Discord_CallSpan`.
        unsafe { *out = Discord_CallSpan { ptr, size } };
    }
}

pub(super) fn deliver_default_device(
    client: *mut Discord_Client,
    cb: AudioDeviceCb,
    free: Discord_FreeFn,
    ud: *mut c_void,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    let run = move || {
        if let Some(f) = boxed.func {
            let dev = Discord_AudioDevice {
                opaque: box_opaque(AudioDeviceData::default_device()),
            };
            // SAFETY: `f` is the caller-supplied C callback expecting a valid `Discord_AudioDevice*`.
            unsafe { f(&dev, boxed.user_data()) };
        }
    };
    if let Some(state) = client_state(client) {
        lock_social(&state, "discord.social.audio").push_cb(run);
    } else {
        run();
    }
}

pub(super) fn deliver_default_devices(
    client: *mut Discord_Client,
    cb: AudioDeviceSpanCb,
    free: Discord_FreeFn,
    ud: *mut c_void,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    let run = move || {
        if let Some(f) = boxed.func {
            let mut dev = [Discord_AudioDevice {
                opaque: box_opaque(AudioDeviceData::default_device()),
            }];
            let span = Discord_AudioDeviceSpan {
                ptr: dev.as_mut_ptr(),
                size: 1,
            };
            // SAFETY: `f` is the caller-supplied C callback; `dev` lives for the duration of the call.
            unsafe { f(span, boxed.user_data()) };
        }
    };
    if let Some(state) = client_state(client) {
        lock_social(&state, "discord.social.audio").push_cb(run);
    } else {
        run();
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentInputDevice(
        client: *mut Discord_Client,
        cb: AudioDeviceCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_device(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentOutputDevice(
        client: *mut Discord_Client,
        cb: AudioDeviceCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_device(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetInputDevices(
        client: *mut Discord_Client,
        cb: AudioDeviceSpanCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_devices(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetOutputDevices(
        client: *mut Discord_Client,
        cb: AudioDeviceSpanCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_devices(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetInputDevice(
        client: *mut Discord_Client,
        device_id: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let id = read_string(device_id);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").current_input_device = id;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetOutputDevice(
        client: *mut Discord_Client,
        device_id: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let id = read_string(device_id);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").current_output_device = id;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetInputVolume(client: *mut Discord_Client) -> f32 {
        client_state(client)
            .map_or(100.0, |s| lock_social(&s, "discord.social.audio").voice_settings.input_volume)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetInputVolume(client: *mut Discord_Client, vol: f32) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.input_volume = vol;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetOutputVolume(client: *mut Discord_Client) -> f32 {
        client_state(client)
            .map_or(100.0, |s| lock_social(&s, "discord.social.audio").voice_settings.output_volume)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetOutputVolume(client: *mut Discord_Client, vol: f32) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.output_volume = vol;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetSelfMuteAll(client: *mut Discord_Client) -> bool {
        client_state(client)
            .is_some_and(|s| lock_social(&s, "discord.social.audio").voice_settings.self_mute)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetSelfMuteAll(client: *mut Discord_Client, mute: bool) {
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.audio");
            st.voice_settings.self_mute = mute;
            for c in st.calls.values() {
                c.lock().self_mute = mute;
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetSelfDeafAll(client: *mut Discord_Client) -> bool {
        client_state(client)
            .is_some_and(|s| lock_social(&s, "discord.social.audio").voice_settings.self_deaf)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetSelfDeafAll(client: *mut Discord_Client, deaf: bool) {
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.audio");
            st.voice_settings.self_deaf = deaf;
            for c in st.calls.values() {
                c.lock().self_deaf = deaf;
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetVoiceSettings(
        client: *mut Discord_Client,
        cb: GetVoiceSettingsCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let settings = client_state(client)
            .map(|s| lock_social(&s, "discord.social.audio").voice_settings.clone())
            .unwrap_or_default();
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                let mut vs = Discord_VoiceSettings {
                    opaque: box_opaque(settings),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting valid result and settings pointers.
                unsafe { f(&mut res, &mut vs, boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetAecDump(_client: *mut Discord_Client, _on: bool) {}
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetAutomaticGainControl(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.agc = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetEchoCancellation(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.echo_cancellation = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetEngineManagedAudioSession(
        _client: *mut Discord_Client,
        _is_engine_managed: bool,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoiseCancellation(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.noise_cancellation = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoiseSuppression(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.noise_suppression = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetOpusHardwareCoding(
        _client: *mut Discord_Client,
        _encode: bool,
        _decode: bool,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoAudioInputThreshold(
        _client: *mut Discord_Client,
        _db: f32,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetSpeakerMode(
        _client: *mut Discord_Client,
        _speaker_mode: bool,
    ) -> bool {
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_ShowAudioRoutePicker(
        _client: *mut Discord_Client,
    ) -> bool {
        false
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDeviceChangeCallback(
        client: *mut Discord_Client,
        cb: DeviceChangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_device_change.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoAudioInputCallback(
        client: *mut Discord_Client,
        cb: BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_no_audio_input.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetVoiceParticipantChangedCallback(
        client: *mut Discord_Client,
        cb: U64U64BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_voice_participant_changed.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetVoiceSettingsUpdatedCallback(
        client: *mut Discord_Client,
        cb: VoiceSettingsUpdatedCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_voice_settings_updated.replace(boxed));
    }
}

// ============================================================================
// Discord Client Guild Voice (offline / empty stubs)
// ============================================================================

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        cb: GetGuildVoiceChannelCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::err(
                        ERROR_TYPE_NETWORK_ERROR,
                        HTTP_STATUS_NOT_FOUND,
                        "offline",
                    )),
                };
                let mut snap = Discord_DiscordClientGuildVoiceSnapshot {
                    opaque: box_opaque(GuildVoiceSnapshotData::default()),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting valid result and snapshot pointers.
                unsafe { f(&mut res, &mut snap, boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.gvoice").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetDiscordClientGuildVoiceChannels(
        client: *mut Discord_Client,
        _guild_id: u64,
        cb: GetGuildChannelsCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting a valid result pointer and span.
                unsafe { f(&mut res, Discord_GuildChannelSpan::default(), boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.gvoice").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_JoinDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        _force: bool,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_LeaveDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SubscribeDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UnsubscribeDiscordClientGuildVoiceChannel(
        _client: *mut Discord_Client,
        _channel_id: u64,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceChannelErrorCallback(
        client: *mut Discord_Client,
        cb: GuildVoiceErrorCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_error.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceMemberAddedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_member_added.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceMemberRemovedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_member_removed.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceMemberUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_member_updated.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceSpeakingStartedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_speaking_started.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceSpeakingStoppedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_speaking_stopped.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientVoiceChannelSelectedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_channel_selected.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientVoiceConnectionStatusChangedCallback(
        client: *mut Discord_Client,
        cb: StringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_guild_voice_conn_status.replace(boxed));
    }
}
