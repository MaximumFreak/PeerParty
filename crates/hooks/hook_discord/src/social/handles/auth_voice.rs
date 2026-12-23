//! Authorization, ClientCreateOptions, and voice settings handle FFI implementations.

#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use crate::sys::ffi::ffi_fn;

use super::super::abi::{
    Discord_AudioDevice, Discord_AuthorizationArgs, Discord_AuthorizationCodeChallenge,
    Discord_AuthorizationCodeVerifier, Discord_ClientCreateOptions,
    Discord_DeviceAuthorizationArgs, Discord_VADThresholdSettings, Discord_VoiceSettings,
    Discord_VoiceStateHandle,
};
use super::super::state::{
    AudioDeviceData, AuthCodeChallengeData, AuthCodeVerifierData, AuthorizationArgsData,
    ClientCreateOptionsData, DeviceAuthorizationArgsData, VadThresholdData, VoiceSettingsData,
    VoiceStateData,
};
use super::{box_opaque, drop_opaque, mut_opaque, ref_opaque};

// ============================================================================
// Authorization types & ClientCreateOptions
// ============================================================================

impl_lifecycle!(
    Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    init = Discord_AuthorizationCodeChallenge_Init,
    drop = Discord_AuthorizationCodeChallenge_Drop,
    clone = Discord_AuthorizationCodeChallenge_Clone
);
impl_copy_prop!(
    Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    method,
    i32,
    set = Discord_AuthorizationCodeChallenge_SetMethod,
    get = Discord_AuthorizationCodeChallenge_Method,
    default = 0
);
impl_str_prop!(
    Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    challenge,
    set = Discord_AuthorizationCodeChallenge_SetChallenge,
    get = Discord_AuthorizationCodeChallenge_Challenge
);

impl_lifecycle!(
    Discord_AuthorizationCodeVerifier,
    AuthCodeVerifierData,
    drop = Discord_AuthorizationCodeVerifier_Drop,
    clone = Discord_AuthorizationCodeVerifier_Clone
);
impl_str_prop!(
    Discord_AuthorizationCodeVerifier,
    AuthCodeVerifierData,
    verifier,
    set = Discord_AuthorizationCodeVerifier_SetVerifier,
    get = Discord_AuthorizationCodeVerifier_Verifier
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_AuthorizationCodeVerifier_SetChallenge(
        h: *mut Discord_AuthorizationCodeVerifier,
        val: *mut Discord_AuthorizationCodeChallenge,
    ) {
        if !h.is_null() && !val.is_null() {
            // SAFETY: Caller guarantees non-null `h` points to a valid verifier handle.
            let Some(d) = (unsafe { mut_opaque::<AuthCodeVerifierData>((*h).opaque) }) else {
                return;
            };
            // SAFETY: Caller guarantees non-null `val` points to a valid challenge handle.
            if let Some(c) = unsafe { ref_opaque::<AuthCodeChallengeData>((*val).opaque) } {
                d.challenge = c.clone();
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_AuthorizationCodeVerifier_Challenge(
        h: *mut Discord_AuthorizationCodeVerifier,
        out: *mut Discord_AuthorizationCodeChallenge,
    ) {
        let c = if !h.is_null() {
            // SAFETY: Caller guarantees non-null `h` points to a valid verifier handle.
            unsafe { ref_opaque::<AuthCodeVerifierData>((*h).opaque) }
                .map(|d| d.challenge.clone())
                .unwrap_or_default()
        } else {
            AuthCodeChallengeData::default()
        };
        if !out.is_null() {
            // SAFETY: Caller guarantees non-null `out` is a writable challenge handle slot.
            unsafe { (*out).opaque = box_opaque(c) };
        }
    }
}

impl_lifecycle!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    init = Discord_AuthorizationArgs_Init,
    drop = Discord_AuthorizationArgs_Drop,
    clone = Discord_AuthorizationArgs_Clone
);
impl_copy_prop!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    client_id,
    u64,
    set = Discord_AuthorizationArgs_SetClientId,
    get = Discord_AuthorizationArgs_ClientId,
    default = 0
);
impl_str_prop!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    scopes,
    set = Discord_AuthorizationArgs_SetScopes,
    get = Discord_AuthorizationArgs_Scopes
);
impl_opt_str_prop!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    state,
    set = Discord_AuthorizationArgs_SetState,
    get = Discord_AuthorizationArgs_State
);
impl_opt_str_prop!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    nonce,
    set = Discord_AuthorizationArgs_SetNonce,
    get = Discord_AuthorizationArgs_Nonce
);
impl_opt_handle_prop!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    code_challenge,
    Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    set = Discord_AuthorizationArgs_SetCodeChallenge,
    get = Discord_AuthorizationArgs_CodeChallenge
);
impl_opt_copy_prop!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    integration_type,
    i32,
    set = Discord_AuthorizationArgs_SetIntegrationType,
    get = Discord_AuthorizationArgs_IntegrationType
);
impl_opt_str_prop!(
    Discord_AuthorizationArgs,
    AuthorizationArgsData,
    custom_scheme_param,
    set = Discord_AuthorizationArgs_SetCustomSchemeParam,
    get = Discord_AuthorizationArgs_CustomSchemeParam
);

impl_lifecycle!(
    Discord_DeviceAuthorizationArgs,
    DeviceAuthorizationArgsData,
    init = Discord_DeviceAuthorizationArgs_Init,
    drop = Discord_DeviceAuthorizationArgs_Drop,
    clone = Discord_DeviceAuthorizationArgs_Clone
);
impl_copy_prop!(
    Discord_DeviceAuthorizationArgs,
    DeviceAuthorizationArgsData,
    client_id,
    u64,
    set = Discord_DeviceAuthorizationArgs_SetClientId,
    get = Discord_DeviceAuthorizationArgs_ClientId,
    default = 0
);
impl_str_prop!(
    Discord_DeviceAuthorizationArgs,
    DeviceAuthorizationArgsData,
    scopes,
    set = Discord_DeviceAuthorizationArgs_SetScopes,
    get = Discord_DeviceAuthorizationArgs_Scopes
);

impl_lifecycle!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    init = Discord_ClientCreateOptions_Init,
    drop = Discord_ClientCreateOptions_Drop,
    clone = Discord_ClientCreateOptions_Clone
);
impl_str_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    web_base,
    set = Discord_ClientCreateOptions_SetWebBase,
    get = Discord_ClientCreateOptions_WebBase
);
impl_str_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    api_base,
    set = Discord_ClientCreateOptions_SetApiBase,
    get = Discord_ClientCreateOptions_ApiBase
);
impl_copy_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    experimental_audio_system,
    i32,
    set = Discord_ClientCreateOptions_SetExperimentalAudioSystem,
    get = Discord_ClientCreateOptions_ExperimentalAudioSystem,
    default = 0
);
impl_copy_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    android_prevent_comms,
    bool,
    set = Discord_ClientCreateOptions_SetExperimentalAndroidPreventCommsForBluetooth,
    get = Discord_ClientCreateOptions_ExperimentalAndroidPreventCommsForBluetooth,
    default = false
);
impl_opt_copy_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    cpu_affinity_mask,
    u64,
    set = Discord_ClientCreateOptions_SetCpuAffinityMask,
    get = Discord_ClientCreateOptions_CpuAffinityMask
);

// ============================================================================
// VoiceStateHandle, VADThresholdSettings, AudioDevice, VoiceSettings
// ============================================================================

impl_lifecycle!(
    Discord_VoiceStateHandle,
    VoiceStateData,
    drop = Discord_VoiceStateHandle_Drop,
    clone = Discord_VoiceStateHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_VoiceStateHandle_SelfDeaf(
        h: *mut Discord_VoiceStateHandle,
    ) -> bool {
        if h.is_null() {
            return false;
        }
        // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_VoiceStateHandle`.
        unsafe { ref_opaque::<VoiceStateData>((*h).opaque) }.is_some_and(|v| v.self_deaf)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_VoiceStateHandle_SelfMute(
        h: *mut Discord_VoiceStateHandle,
    ) -> bool {
        if h.is_null() {
            return false;
        }
        // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_VoiceStateHandle`.
        unsafe { ref_opaque::<VoiceStateData>((*h).opaque) }.is_some_and(|v| v.self_mute)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_VADThresholdSettings_Drop(
        h: *mut Discord_VADThresholdSettings,
    ) {
        if !h.is_null() {
            // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_VADThresholdSettings` slot.
            unsafe { drop_opaque::<VadThresholdData>(&mut (*h).opaque) };
        }
    }
}
impl_copy_prop!(
    Discord_VADThresholdSettings,
    VadThresholdData,
    threshold,
    f32,
    set = Discord_VADThresholdSettings_SetVadThreshold,
    get = Discord_VADThresholdSettings_VadThreshold,
    default = -60.0
);
impl_copy_prop!(
    Discord_VADThresholdSettings,
    VadThresholdData,
    automatic,
    bool,
    set = Discord_VADThresholdSettings_SetAutomatic,
    get = Discord_VADThresholdSettings_Automatic,
    default = true
);

impl_lifecycle!(
    Discord_AudioDevice,
    AudioDeviceData,
    drop = Discord_AudioDevice_Drop,
    clone = Discord_AudioDevice_Clone
);
impl_str_prop!(
    Discord_AudioDevice,
    AudioDeviceData,
    id,
    set = Discord_AudioDevice_SetId,
    get = Discord_AudioDevice_Id
);
impl_str_prop!(
    Discord_AudioDevice,
    AudioDeviceData,
    name,
    set = Discord_AudioDevice_SetName,
    get = Discord_AudioDevice_Name
);
impl_copy_prop!(
    Discord_AudioDevice,
    AudioDeviceData,
    is_default,
    bool,
    set = Discord_AudioDevice_SetIsDefault,
    get = Discord_AudioDevice_IsDefault,
    default = false
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_AudioDevice_Equals(
        h: *mut Discord_AudioDevice,
        rhs: *const Discord_AudioDevice,
    ) -> bool {
        if h.is_null() || rhs.is_null() {
            return false;
        }
        // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_AudioDevice` handle.
        let a = unsafe { ref_opaque::<AudioDeviceData>((*h).opaque) };
        // SAFETY: Caller guarantees non-null `rhs` points to a valid `Discord_AudioDevice` handle.
        let b = unsafe { ref_opaque::<AudioDeviceData>((*rhs).opaque) };
        a == b
    }
}

impl_lifecycle!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    drop = Discord_VoiceSettings_Drop,
    clone = Discord_VoiceSettings_Clone
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    self_mute,
    bool,
    set = Discord_VoiceSettings_SetSelfMute,
    get = Discord_VoiceSettings_SelfMute,
    default = false
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    self_deaf,
    bool,
    set = Discord_VoiceSettings_SetSelfDeaf,
    get = Discord_VoiceSettings_SelfDeaf,
    default = false
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    input_mode,
    i32,
    set = Discord_VoiceSettings_SetInputMode,
    get = Discord_VoiceSettings_InputMode,
    default = 0
);
impl_str_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    ptt_key,
    set = Discord_VoiceSettings_SetPttKey,
    get = Discord_VoiceSettings_PttKey
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    input_volume,
    f32,
    set = Discord_VoiceSettings_SetInputVolume,
    get = Discord_VoiceSettings_InputVolume,
    default = 100.0
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    output_volume,
    f32,
    set = Discord_VoiceSettings_SetOutputVolume,
    get = Discord_VoiceSettings_OutputVolume,
    default = 100.0
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    agc,
    bool,
    set = Discord_VoiceSettings_SetAutomaticGainControl,
    get = Discord_VoiceSettings_AutomaticGainControl,
    default = true
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    echo_cancellation,
    bool,
    set = Discord_VoiceSettings_SetEchoCancellation,
    get = Discord_VoiceSettings_EchoCancellation,
    default = true
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    noise_suppression,
    bool,
    set = Discord_VoiceSettings_SetNoiseSuppression,
    get = Discord_VoiceSettings_NoiseSuppression,
    default = true
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    noise_cancellation,
    bool,
    set = Discord_VoiceSettings_SetNoiseCancellation,
    get = Discord_VoiceSettings_NoiseCancellation,
    default = false
);
