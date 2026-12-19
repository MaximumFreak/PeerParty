//! EOS voice and room data (EOS_RTC, EOS_RTCAudio, EOS_RTCData, and the lobby's RTC
//! room) on PeerParty's LAN voice rooms (voice.rs).
//!
//! Rooms and participants are tracked, and `SendAudio` / `SendData` carry the audio and
//! data over the LAN. Struct layouts are from the SDK's eos_rtc_types.h,
//! eos_rtc_audio_types.h, eos_rtc_data_types.h and eos_lobby_types.h (1.19).
//!
//! - A room is joined by name (`EOS_RTC_JoinRoom`) or through a lobby: every LAN lobby
//!   has a room (`<lobby id>:peerparty-voice`) once the game uses lobby voice (it
//!   created a lobby with `bEnableRTCRoom`, or asked for the room's name or connection
//!   state). Joins follow the lobby unless the game joins the room by hand.
//! - Participants appear as their copies join the room (ParticipantStatusChanged,
//!   RTCData's ParticipantUpdated); a listener added once the room has filled hears
//!   who is already there. Speaking shows in RTCAudio's ParticipantUpdated.
//! - Audio: with manual audio input the game's `SendAudio` frames go to the room; else
//!   PeerParty's microphone does (voice.rs). Arriving audio goes to the game's
//!   `AudioBeforeRender` listeners and, unless manual audio output is on, to the
//!   speakers. `AudioBeforeSend` never fires (the microphone isn't the game's here).
//! - Devices: Windows' microphones and speakers, by endpoint id and name, the system
//!   default marked as EOS's default (EOS plays on it until the game picks another).
//!   The device settings move PeerParty's microphone and speakers (voice.rs; an empty
//!   id is the default device); AudioDevicesChanged fires when Windows' list changes.
//!
//! Tested from two Python copies on the EOS SDK (tests/sdk/eos_rtc_test.py); not
//! yet in a game.

use peerparty_core::sync::traced::Mutex;
use std::collections::HashMap;
use std::ffi::c_char;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use peerparty_core::{Event, Lan};

use super::abi::result::*;
use super::ids::{self, intern, text};
use super::{
    Kind, add_listener, call, for_each_listener, hand_out, lan, later, owned_str, release,
    remove_listener, trace,
};
use crate::voice::{self, Frame, RoomEvent};

const LOBBY_ROOM_SUFFIX: &str = ":peerparty-voice";
/// EOS_RTCDATA_MAX_PACKET_SIZE.
const MAX_DATA: u32 = 1170;
const LIMIT_EXCEEDED: i32 = 22;
const AUDIO_ENABLED: i32 = 1;
const DATA_ENABLED: i32 = 1;
const STATUS_JOINED: i32 = 0;
const STATUS_LEFT: i32 = 1;
/// Fake interface handles: every RTCAudio / RTCData function is PeerParty's, so the
/// SDK never sees them.
const AUDIO_HANDLE: usize = 0x5050_A0D0;
const DATA_HANDLE: usize = 0x5050_DA7A;

fn init_lobby_rooms() -> Mutex<HashMap<String, bool>> {
    Mutex::new("eos.rtc.lobby_rooms", HashMap::new())
}

fn init_lobby_wishes() -> Mutex<HashMap<String, RoomWish>> {
    Mutex::new("eos.rtc.lobby_wishes", HashMap::new())
}

fn init_kept() -> Mutex<HashMap<(bool, String, String, bool), usize>> {
    Mutex::new("eos.rtc.kept", HashMap::new())
}

/// Process-global EOS RTC / lobby voice state and cached device info pointers.
///
/// # Lock ordering
/// `lobby_rooms`, `lobby_wishes`, `kept`, and `last_sync` are leaf locks, never nested with
/// each other and never held while invoking voice backend calls or game callbacks.
/// `lobby_voice`, `local`, and `devices_seen` are lock-free atomics; `audio_init` runs once
/// via `Once`.
struct RtcState {
    /// The game uses lobby voice rooms.
    lobby_voice: AtomicBool,
    /// Lobby ids whose room we're in, and lobbies whose room the game left by hand.
    lobby_rooms: LazyLock<Mutex<HashMap<String, bool>>>,
    local: AtomicUsize,
    /// What the game asked for each lobby's room (CreateLobby's or JoinRTCRoom's
    /// LocalRTCOptions); a lobby not here gets the SDK's defaults.
    lobby_wishes: LazyLock<Mutex<HashMap<String, RoomWish>>>,
    audio_init: std::sync::Once,
    kept: LazyLock<Mutex<HashMap<(bool, String, String, bool), usize>>>,
    devices_seen: std::sync::atomic::AtomicU64,
    last_sync: Mutex<Option<std::time::Instant>>,
}

impl RtcState {
    const fn new() -> Self {
        Self {
            lobby_voice: AtomicBool::new(false),
            lobby_rooms: LazyLock::new(init_lobby_rooms),
            local: AtomicUsize::new(0),
            lobby_wishes: LazyLock::new(init_lobby_wishes),
            audio_init: std::sync::Once::new(),
            kept: LazyLock::new(init_kept),
            devices_seen: std::sync::atomic::AtomicU64::new(0),
            last_sync: Mutex::new("eos.rtc.last", None),
        }
    }
}

static STATE: RtcState = RtcState::new();

fn key(room: &str) -> String {
    format!("eos:{room}")
}

pub(crate) fn lobby_room(lobby: &str) -> String {
    format!("{lobby}{LOBBY_ROOM_SUFFIX}")
}

fn local() -> usize {
    match STATE.local.load(Ordering::Relaxed) {
        0 => lan().map(|l| ids::puid(l.me())).unwrap_or(0),
        v => v,
    }
}

fn str_of(p: *const c_char) -> String {
    unsafe { text(p) }.unwrap_or_default()
}

#[allow(non_snake_case)]
#[repr(C)]
struct LocalRtcOptions {
    ApiVersion: i32,
    Flags: u32,
    bUseManualAudioInput: i32,
    bUseManualAudioOutput: i32,
    /// Present since version 1 (EOS_LOBBY_LOCALRTCOPTIONS_API_LATEST = 1; v2 added Reserved).
    bLocalAudioDeviceInputStartsMuted: i32,
}

/// How the game wants a lobby's room: (manual input, manual output, starts muted).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct RoomWish {
    manual_in: bool,
    manual_out: bool,
    muted: bool,
}

impl RoomWish {
    fn of(options: usize) -> RoomWish {
        if options == 0 {
            return RoomWish::default();
        }
        let ptr = options as *const LocalRtcOptions;
        let api_version = unsafe { std::ptr::addr_of!((*ptr).ApiVersion).read() };
        if api_version < 1 {
            return RoomWish::default();
        }
        let (manual_in, manual_out, muted) = unsafe {
            (
                std::ptr::addr_of!((*ptr).bUseManualAudioInput).read() != 0,
                std::ptr::addr_of!((*ptr).bUseManualAudioOutput).read() != 0,
                std::ptr::addr_of!((*ptr).bLocalAudioDeviceInputStartsMuted).read() != 0,
            )
        };
        RoomWish {
            manual_in,
            manual_out,
            muted,
        }
    }
}

/// The game created a lobby with a voice room (`lobby`), or asked for one's room again;
/// `options` is its LocalRTCOptions.
pub(crate) fn lobby_voice_for(lobby: &str, options: usize) {
    if !STATE.lobby_voice.swap(true, Ordering::Relaxed) {
        log_once("lobby voice rooms on");
    }
    let mut w = super::lock_sdk(&STATE.lobby_wishes, "eos.rtc.lobby_wishes");
    if w.len() < 256 || w.contains_key(lobby) {
        w.insert(lobby.to_string(), RoomWish::of(options));
    }
}

/// The game created a lobby with a voice room (its id not known yet): rooms are on.
pub(crate) fn lobby_voice(_options: usize) {
    if !STATE.lobby_voice.swap(true, Ordering::Relaxed) {
        log_once("lobby voice rooms on");
    }
}

/// Whether a lobby has a voice room: its creator asked for one (lobby.rs keeps that
/// with the lobby, so every member's PC knows).
fn lobby_has_room(lobby: &peerparty_core::Lobby) -> bool {
    super::lobby::has_rtc_room(lobby)
}

fn log_once(what: &str) {
    crate::log::throttled_key(("eos-rtc", &what), 1, |_| crate::log!("eos-rtc {what}"));
}

pub(super) fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_RTC_GetAudioInterface" => get_audio as *const () as usize,
        "EOS_RTC_GetDataInterface" => get_data as *const () as usize,
        "EOS_RTC_JoinRoom" => join_room as *const () as usize,
        "EOS_RTC_LeaveRoom" => leave_room as *const () as usize,
        "EOS_RTC_BlockParticipant" => block_participant as *const () as usize,
        "EOS_RTC_AddNotifyParticipantStatusChanged" => {
            notify_participant_status as *const () as usize
        }
        "EOS_RTC_AddNotifyDisconnected"
        | "EOS_RTC_AddNotifyRoomBeforeJoin"
        | "EOS_RTC_AddNotifyRoomStatisticsUpdated"
        | "EOS_RTCAudio_AddNotifyAudioInputState"
        | "EOS_RTCAudio_AddNotifyAudioOutputState"
        | "EOS_RTCAudio_AddNotifyAudioBeforeSend" => notify_never as *const () as usize,
        "EOS_RTC_SetSetting" | "EOS_RTC_SetRoomSetting" => success as *const () as usize,
        "EOS_RTCAudio_AddNotifyAudioDevicesChanged" => notify_devices_changed as *const () as usize,
        "EOS_RTCAudio_SendAudio" => send_audio as *const () as usize,
        "EOS_RTCAudio_UpdateSending" => update_sending as *const () as usize,
        "EOS_RTCAudio_UpdateReceiving" => update_receiving as *const () as usize,
        "EOS_RTCAudio_UpdateSendingVolume" => update_sending_volume as *const () as usize,
        "EOS_RTCAudio_UpdateReceivingVolume" => update_receiving_volume as *const () as usize,
        "EOS_RTCAudio_UpdateParticipantVolume" => update_participant_volume as *const () as usize,
        "EOS_RTCAudio_AddNotifyParticipantUpdated" => {
            notify_audio_participant as *const () as usize
        }
        "EOS_RTCAudio_AddNotifyAudioBeforeRender" => notify_before_render as *const () as usize,
        "EOS_RTCAudio_RegisterPlatformUser" | "EOS_RTCAudio_UnregisterPlatformUser" => {
            platform_user as *const () as usize
        }
        "EOS_RTCAudio_QueryInputDevicesInformation"
        | "EOS_RTCAudio_QueryOutputDevicesInformation" => query_devices as *const () as usize,
        "EOS_RTCAudio_GetInputDevicesCount" | "EOS_RTCAudio_GetAudioInputDevicesCount" => {
            input_count as *const () as usize
        }
        "EOS_RTCAudio_GetOutputDevicesCount" | "EOS_RTCAudio_GetAudioOutputDevicesCount" => {
            output_count as *const () as usize
        }
        "EOS_RTCAudio_CopyInputDeviceInformationByIndex" => copy_input as *const () as usize,
        "EOS_RTCAudio_CopyOutputDeviceInformationByIndex" => copy_output as *const () as usize,
        "EOS_RTCAudio_InputDeviceInformation_Release"
        | "EOS_RTCAudio_OutputDeviceInformation_Release" => release_device as *const () as usize,
        "EOS_RTCAudio_GetAudioInputDeviceByIndex" => input_by_index as *const () as usize,
        "EOS_RTCAudio_GetAudioOutputDeviceByIndex" => output_by_index as *const () as usize,
        "EOS_RTCAudio_SetInputDeviceSettings" => input_settings as *const () as usize,
        "EOS_RTCAudio_SetOutputDeviceSettings" => output_settings as *const () as usize,
        "EOS_RTCAudio_SetAudioInputSettings" => old_input_settings as *const () as usize,
        "EOS_RTCAudio_SetAudioOutputSettings" => old_output_settings as *const () as usize,
        "EOS_RTCAudio_RegisterPlatformAudioUser" | "EOS_RTCAudio_UnregisterPlatformAudioUser" => {
            success as *const () as usize
        }
        "EOS_RTCData_AddNotifyDataReceived" => notify_data as *const () as usize,
        "EOS_RTCData_AddNotifyParticipantUpdated" => notify_data_participant as *const () as usize,
        "EOS_RTCData_SendData" => send_data as *const () as usize,
        "EOS_RTCData_UpdateSending" => data_sending as *const () as usize,
        "EOS_RTCData_UpdateReceiving" => data_receiving as *const () as usize,
        "EOS_Lobby_GetRTCRoomName" => get_rtc_room_name as *const () as usize,
        "EOS_Lobby_IsRTCRoomConnected" => is_rtc_room_connected as *const () as usize,
        "EOS_Lobby_AddNotifyRTCRoomConnectionChanged" => notify_lobby_room as *const () as usize,
        "EOS_Lobby_JoinRTCRoom" => join_lobby_room as *const () as usize,
        "EOS_Lobby_LeaveRTCRoom" => leave_lobby_room as *const () as usize,
        n if n.starts_with("EOS_RTC_RemoveNotify")
            || n.starts_with("EOS_RTCAudio_RemoveNotify")
            || n.starts_with("EOS_RTCData_RemoveNotify") =>
        {
            remove_notify as *const () as usize
        }
        _ => return None,
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_audio(_h: usize) -> usize {
        // EOS plays on the system's default devices until the game picks others.
        STATE.audio_init.call_once(|| {
            voice::choose_device(false, voice::Choice::System);
            voice::choose_device(true, voice::Choice::System);
            voice::watch_devices();
        });
        AUDIO_HANDLE
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_data(_h: usize) -> usize {
        DATA_HANDLE
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn success(_h: usize, _o: usize) -> i32 {
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_never(_h: usize, _o: usize, cd: usize, cb: usize) -> u64 {
        add_listener(Kind::Never, cb, cd, None)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn remove_notify(_h: usize, id: u64) {
        remove_listener(id);
    }
}

/// Options that start `{ApiVersion, LocalUserId, RoomName}` (most of RTC's).
#[allow(non_snake_case)]
#[repr(C)]
struct RoomOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
}

fn room_of(o: *const RoomOptions) -> Option<(usize, String)> {
    if o.is_null() {
        return None;
    }
    let o = unsafe { &*o };
    Some((o.LocalUserId, str_of(o.RoomName)))
}

/// Completion info that starts `{ResultCode, ClientData, LocalUserId, RoomName}`,
/// followed by `tail` (the call's own fields).
#[repr(C)]
struct RoomDone<T> {
    result: i32,
    client_data: usize,
    local: usize,
    room: *const c_char,
    tail: T,
}

/// Tails `{ParticipantId, flag}` and `{ParticipantId, Volume}`.
#[repr(C)]
struct PeerFlag {
    peer: usize,
    flag: i32,
}

#[repr(C)]
struct PeerVolume {
    peer: usize,
    volume: f32,
}

fn complete<T: Send + 'static>(cb: usize, cd: usize, r: i32, local: usize, room: &str, tail: T) {
    let room = intern(room) as usize;
    later(move || {
        let info = RoomDone {
            result: r,
            client_data: cd,
            local,
            room: room as *const c_char,
            tail,
        };
        unsafe { call(cb, &info) };
    });
}

// ---- EOS_RTC ----

#[allow(non_snake_case)]
#[repr(C)]
struct JoinRoomOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    ClientBaseUrl: *const c_char,
    ParticipantToken: *const c_char,
    ParticipantId: usize,
    Flags: u32,
    bManualAudioInputEnabled: i32,
    bManualAudioOutputEnabled: i32,
}

/// JoinRoom's completion tail: RoomOptionsCount, RoomOptions.
#[repr(C)]
struct NoRoomOptions {
    count: u32,
    options: usize,
}

/// The room a JoinRoom asks for and its LAN voice room key: from the room name alone, so every
/// copy joining a name is in one room. `ClientBaseUrl` and `ParticipantToken` are not read.
fn join_target(o: &JoinRoomOptions) -> Option<(String, String)> {
    let room = str_of(o.RoomName);
    (!room.is_empty()).then(|| {
        let k = key(&room);
        (room, k)
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn join_room(_h: usize, o: *const JoinRoomOptions, cd: usize, cb: usize) {
        let (Some(lan), false) = (lan(), o.is_null()) else {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", NoRoomOptions { count: 0, options: 0 });
        };
        let o = unsafe { &*o };
        let Some((room, voice_key)) = join_target(o) else {
            return complete(cb, cd, INVALID_PARAMETERS, o.LocalUserId, "", NoRoomOptions { count: 0, options: 0 });
        };
        STATE.local.store(o.LocalUserId, Ordering::Relaxed);
        voice::join(lan, &voice_key, o.bManualAudioInputEnabled == 0, o.bManualAudioOutputEnabled == 0);
        trace("EOS_RTC_JoinRoom", || format!("{room} flags={:#x}", o.Flags));
        complete(cb, cd, SUCCESS, o.LocalUserId, &room, NoRoomOptions { count: 0, options: 0 });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn leave_room(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) {
        let Some((local, room)) = room_of(o) else {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", ());
        };
        let left = lan().is_some_and(|l| voice::leave(l, &key(&room)));
        complete(cb, cd, if left { SUCCESS } else { NOT_FOUND }, local, &room, ());
    }
}

#[allow(non_snake_case)]
#[repr(C)]
struct BlockOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    bBlocked: i32,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn block_participant(_h: usize, o: *const BlockOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", PeerFlag { peer: 0, flag: 0 });
        }
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let r = match ids::peer_of_puid(o.ParticipantId) {
            Some(p) if voice::set_blocked(&key(&room), p, o.bBlocked != 0) => SUCCESS,
            _ => NOT_FOUND,
        };
        complete(cb, cd, r, o.LocalUserId, &room, PeerFlag { peer: o.ParticipantId, flag: o.bBlocked });
    }
}

fn notify_room(kind: Kind, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
    let room = room_of(o).map(|(_, r)| r).filter(|r| !r.is_empty());
    add_listener(kind, cb, cd, room)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_participant_status(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
        let id = notify_room(Kind::RtcParticipantStatus, o, cd, cb);
        replay_members(o, id, move |me, name, puid| {
            let info = ParticipantStatusInfo {
                ClientData: cd,
                LocalUserId: me,
                RoomName: name,
                ParticipantId: puid,
                ParticipantStatus: STATUS_JOINED,
                ParticipantMetadataCount: 0,
                ParticipantMetadata: 0,
                bParticipantInBlocklist: 0,
            };
            unsafe { call(cb, &info) };
        });
        id
    }
}

/// A LAN room fills within a tick, long before Epic's would have: a listener added
/// after that hears, on the next tick, who is already there (only it; earlier
/// listeners heard the joins as they happened). Not once it's removed: its client data
/// may be freed by then.
fn replay_members(
    o: *const RoomOptions,
    id: u64,
    f: impl Fn(usize, *const c_char, usize) + Send + 'static,
) {
    let Some((_, room)) = room_of(o) else { return };
    let members = voice::members(&key(&room));
    if members.is_empty() {
        return;
    }
    let name = intern(&room) as usize;
    later(move || {
        for p in members {
            if !super::listener_registered(id) {
                return;
            }
            f(local(), name as *const c_char, ids::puid(p));
        }
    });
}

// ---- EOS_RTCAudio ----

#[allow(non_snake_case)]
#[repr(C)]
struct AudioBuffer {
    ApiVersion: i32,
    Frames: *mut i16,
    FramesCount: u32,
    SampleRate: u32,
    Channels: u32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct SendAudioOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    Buffer: *const AudioBuffer,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_audio(_h: usize, o: *const SendAudioOptions) -> i32 {
        let (Some(lan), false) = (lan(), o.is_null()) else { return INVALID_PARAMETERS };
        let o = unsafe { &*o };
        if o.Buffer.is_null() {
            return INVALID_PARAMETERS;
        }
        let b = unsafe { &*o.Buffer };
        if b.Frames.is_null() || b.FramesCount == 0 || b.Channels == 0 || b.SampleRate == 0 {
            return INVALID_PARAMETERS;
        }
        const MAX_AUDIO_SAMPLES: usize = 1 << 20;
        let Some(n) = (b.FramesCount as usize).checked_mul(b.Channels as usize) else {
            return INVALID_PARAMETERS;
        };
        let Some(samples) = (unsafe {
            crate::sys::ffi::read_unaligned_vec(b.Frames, n, MAX_AUDIO_SAMPLES)
        }) else {
            return INVALID_PARAMETERS;
        };
        let room = str_of(o.RoomName);
        let f = Frame { rate: b.SampleRate, channels: b.Channels, samples };
        if voice::send_audio(lan, &key(&room), &f) { SUCCESS } else { NOT_FOUND }
    }
}

#[allow(non_snake_case)]
#[repr(C)]
struct StatusOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    Status: i32,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn update_sending(_h: usize, o: *const StatusOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", 0i32);
        }
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = voice::set_sending(&key(&room), o.Status == AUDIO_ENABLED);
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, o.Status);
    }
}

/// UpdateReceiving (audio) and RTCData's UpdateReceiving share this layout.
#[allow(non_snake_case)]
#[repr(C)]
struct ReceivingOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    bEnabled: i32,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn update_receiving(_h: usize, o: *const ReceivingOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", PeerFlag { peer: 0, flag: 0 });
        }
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let peer = ids::peer_of_puid(o.ParticipantId);
        let ok = (o.ParticipantId == 0 || peer.is_some()) && voice::set_receiving(&key(&room), peer, o.bEnabled != 0);
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, PeerFlag { peer: o.ParticipantId, flag: o.bEnabled });
    }
}

#[allow(non_snake_case)]
#[repr(C)]
struct VolumeOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    Volume: f32,
}

crate::sys::ffi::ffi_fn! {
    /// Sending volume scales our voice as it goes to the room; receiving volume scales
    /// everything PeerParty plays from it.
    unsafe extern "system" fn update_sending_volume(_h: usize, o: *const VolumeOptions, cd: usize, cb: usize) {
        update_volume(o, cd, cb, voice::set_sending_volume)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn update_receiving_volume(_h: usize, o: *const VolumeOptions, cd: usize, cb: usize) {
        update_volume(o, cd, cb, |room, v| voice::set_volume(room, None, v))
    }
}

fn update_volume(o: *const VolumeOptions, cd: usize, cb: usize, set: impl Fn(&str, f32) -> bool) {
    if o.is_null() {
        return complete(cb, cd, INVALID_PARAMETERS, 0, "", 0f32);
    }
    let o = unsafe { &*o };
    let room = str_of(o.RoomName);
    let ok = set(&key(&room), o.Volume);
    complete(
        cb,
        cd,
        if ok { SUCCESS } else { NOT_FOUND },
        o.LocalUserId,
        &room,
        o.Volume,
    );
}

#[allow(non_snake_case)]
#[repr(C)]
struct ParticipantVolumeOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    Volume: f32,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn update_participant_volume(_h: usize, o: *const ParticipantVolumeOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", PeerVolume { peer: 0, volume: 0.0 });
        }
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = ids::peer_of_puid(o.ParticipantId).is_some_and(|p| voice::set_volume(&key(&room), Some(p), o.Volume));
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, PeerVolume { peer: o.ParticipantId, volume: o.Volume });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_audio_participant(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
        notify_room(Kind::RtcAudioParticipant, o, cd, cb)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_before_render(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
        notify_room(Kind::RtcBeforeRender, o, cd, cb)
    }
}

#[allow(non_snake_case)]
#[repr(C)]
struct PlatformUserOptions {
    ApiVersion: i32,
    PlatformUserId: *const c_char,
}

#[repr(C)]
struct PlatformUserInfo {
    result: i32,
    client_data: usize,
    user: *const c_char,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn platform_user(_h: usize, o: *const PlatformUserOptions, cd: usize, cb: usize) {
        let (r, user) = if o.is_null() {
            (INVALID_PARAMETERS, 0)
        } else {
            (SUCCESS, intern(&str_of(unsafe { (*o).PlatformUserId })) as usize)
        };
        later(move || {
            let info = PlatformUserInfo { result: r, client_data: cd, user: user as *const c_char };
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_devices(_h: usize, _o: usize, cd: usize, cb: usize) {
        later(move || {
            let info = super::abi::Completion { ResultCode: SUCCESS, ClientData: cd };
            unsafe { call(cb, &info) };
        });
    }
}

/// Input and output device information share one layout (and the deprecated
/// AudioInputDeviceInfo / AudioOutputDeviceInfo too).
#[allow(non_snake_case)]
#[repr(C)]
struct DeviceInfo {
    ApiVersion: i32,
    bDefaultDevice: i32,
    DeviceId: *const c_char,
    DeviceName: *const c_char,
}

#[allow(non_snake_case)]
#[repr(C)]
struct IndexOptions {
    ApiVersion: i32,
    DeviceIndex: u32,
}

/// Windows' devices one way, and which is EOS's default (the system default).
fn device_list(output: bool) -> Vec<(voice::Endpoint, bool)> {
    let snap = voice::snapshot();
    let side = snap.side(output);
    side.list
        .iter()
        .map(|e| (e.clone(), side.system.as_deref() == Some(e.id.as_str())))
        .collect()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn input_count(_h: usize, _o: usize) -> u32 {
        device_list(false).len() as u32
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_count(_h: usize, _o: usize) -> u32 {
        device_list(true).len() as u32
    }
}

unsafe fn copy_device(o: *const IndexOptions, out: *mut usize, output: bool) -> i32 {
    if o.is_null() || out.is_null() {
        return INVALID_PARAMETERS;
    }
    unsafe { *out = 0 };
    let Some((e, default)) = device_list(output)
        .into_iter()
        .nth(unsafe { (*o).DeviceIndex } as usize)
    else {
        return NOT_FOUND;
    };
    let mut keep = Vec::new();
    let info = DeviceInfo {
        ApiVersion: 1,
        bDefaultDevice: default as i32,
        DeviceId: owned_str(&mut keep, &e.id),
        DeviceName: owned_str(&mut keep, &e.name),
    };
    unsafe { *out = hand_out(info, keep) };
    SUCCESS
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn copy_input(_h: usize, o: *const IndexOptions, out: *mut usize) -> i32 {
        unsafe { copy_device(o, out, false) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn copy_output(_h: usize, o: *const IndexOptions, out: *mut usize) -> i32 {
        unsafe { copy_device(o, out, true) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn release_device(p: usize) {
        release(p);
    }
}

/// The deprecated by-index calls hand out a pointer the SDK owns: each distinct
/// device's info is made once and kept.
fn device_by_index(o: *const IndexOptions, output: bool) -> usize {
    struct Kept(DeviceInfo);
    unsafe impl Send for Kept {}
    if o.is_null() {
        return 0;
    }
    let Some((e, default)) = device_list(output)
        .into_iter()
        .nth(unsafe { (*o).DeviceIndex } as usize)
    else {
        return 0;
    };
    let mut kept = super::lock_sdk(&STATE.kept, "eos.rtc.kept");
    *kept
        .entry((output, e.id.clone(), e.name.clone(), default))
        .or_insert_with(|| {
            let info = Box::leak(Box::new(Kept(DeviceInfo {
                ApiVersion: 1,
                bDefaultDevice: default as i32,
                DeviceId: intern(&e.id),
                DeviceName: intern(&e.name),
            })));
            &info.0 as *const DeviceInfo as usize
        })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn input_by_index(_h: usize, o: *const IndexOptions) -> usize {
        device_by_index(o, false)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_by_index(_h: usize, o: *const IndexOptions) -> usize {
        device_by_index(o, true)
    }
}

/// Device settings start `{ApiVersion, LocalUserId, RealDeviceId}` (the deprecated
/// SetAudioInput/OutputSettings' DeviceId is in the same place).
#[allow(non_snake_case)]
#[repr(C)]
struct DeviceSettingsOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RealDeviceId: *const c_char,
}

#[repr(C)]
struct DeviceSettingsInfo {
    result: i32,
    client_data: usize,
    device: *const c_char,
}

/// The game's device: an empty id is the default device.
unsafe fn choose(o: *const DeviceSettingsOptions, output: bool) -> Option<String> {
    if o.is_null() {
        return None;
    }
    let id = str_of(unsafe { (*o).RealDeviceId });
    voice::choose_device(
        output,
        if id.is_empty() {
            voice::Choice::System
        } else {
            voice::Choice::Device(id.clone())
        },
    );
    Some(id)
}

unsafe fn device_settings(o: *const DeviceSettingsOptions, cd: usize, cb: usize, output: bool) {
    let (r, device) = match unsafe { choose(o, output) } {
        Some(id) => (SUCCESS, intern(&id) as usize),
        None => (INVALID_PARAMETERS, 0),
    };
    later(move || {
        let info = DeviceSettingsInfo {
            result: r,
            client_data: cd,
            device: device as *const c_char,
        };
        unsafe { call(cb, &info) };
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn input_settings(_h: usize, o: *const DeviceSettingsOptions, cd: usize, cb: usize) {
        unsafe { device_settings(o, cd, cb, false) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_settings(_h: usize, o: *const DeviceSettingsOptions, cd: usize, cb: usize) {
        unsafe { device_settings(o, cd, cb, true) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn old_input_settings(_h: usize, o: *const DeviceSettingsOptions) -> i32 {
        if unsafe { choose(o, false) }.is_some() { SUCCESS } else { INVALID_PARAMETERS }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn old_output_settings(_h: usize, o: *const DeviceSettingsOptions) -> i32 {
        if unsafe { choose(o, true) }.is_some() { SUCCESS } else { INVALID_PARAMETERS }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_devices_changed(_h: usize, _o: usize, cd: usize, cb: usize) -> u64 {
        add_listener(Kind::RtcAudioDevices, cb, cd, None)
    }
}

/// Windows' devices changed since the last look: AudioDevicesChanged.
fn devices_changed() {
    let now = voice::devices_version();
    let before = STATE.devices_seen.swap(now, Ordering::Relaxed);
    if before == 0 || before == now {
        return;
    }
    #[allow(non_snake_case)]
    #[repr(C)]
    struct Info {
        ClientData: usize,
    }
    for_each_listener(Kind::RtcAudioDevices, None, |f, cd| {
        unsafe { call(f, &Info { ClientData: cd }) };
    });
}

// ---- EOS_RTCData ----

#[allow(non_snake_case)]
#[repr(C)]
struct SendDataOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    DataLengthBytes: u32,
    Data: *const u8,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_data(_h: usize, o: *const SendDataOptions) -> i32 {
        let (Some(lan), false) = (lan(), o.is_null()) else { return INVALID_PARAMETERS };
        let o = unsafe { &*o };
        if o.DataLengthBytes > MAX_DATA {
            return LIMIT_EXCEEDED;
        }
        let Some(data) = (unsafe {
            crate::sys::ffi::bounded_bytes(o.Data, o.DataLengthBytes as usize, MAX_DATA as usize)
        }) else {
            return INVALID_PARAMETERS;
        };
        let data = data.to_vec();
        let room = str_of(o.RoomName);
        if voice::send_data(lan, &key(&room), &data) { SUCCESS } else { NOT_FOUND }
    }
}

#[allow(non_snake_case)]
#[repr(C)]
struct DataSendingOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    bDataEnabled: i32,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn data_sending(_h: usize, o: *const DataSendingOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", 0i32);
        }
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = voice::set_data_sending(&key(&room), o.bDataEnabled != 0);
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, o.bDataEnabled);
    }
}

crate::sys::ffi::ffi_fn! {
    /// Receiving data is always on (the data is the game's own; it can ignore it).
    unsafe extern "system" fn data_receiving(_h: usize, o: *const ReceivingOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", PeerFlag { peer: 0, flag: 0 });
        }
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = voice::joined(&key(&room));
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, PeerFlag { peer: o.ParticipantId, flag: o.bEnabled });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_data(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
        notify_room(Kind::RtcData, o, cd, cb)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_data_participant(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
        let id = notify_room(Kind::RtcDataParticipant, o, cd, cb);
        replay_members(o, id, move |me, name, puid| {
            let info = DataParticipantInfo {
                ClientData: cd,
                LocalUserId: me,
                RoomName: name,
                ParticipantId: puid,
                DataStatus: DATA_ENABLED,
            };
            unsafe { call(cb, &info) };
        });
        id
    }
}

// ---- the lobby's room ----

#[allow(non_snake_case)]
#[repr(C)]
struct LobbyRoomOptions {
    ApiVersion: i32,
    LobbyId: *const c_char,
    LocalUserId: usize,
    LocalRTCOptions: usize,
}

/// Whether we're in `lobby` and it has a voice room.
fn in_room_lobby(lobby: &str) -> bool {
    lan().is_some_and(|l| {
        l.my_lobbies("eos.lobby")
            .iter()
            .any(|x| x.id == lobby && lobby_has_room(x))
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_rtc_room_name(
        _h: usize,
        o: *const LobbyRoomOptions,
        out: *mut c_char,
        len: *mut u32,
    ) -> i32 {
        if o.is_null() || len.is_null() {
            return INVALID_PARAMETERS;
        }
        // Asking is no reason to start voice: only a lobby with a room has one.
        let lobby = str_of(unsafe { (*o).LobbyId });
        if !in_room_lobby(&lobby) {
            return NOT_FOUND;
        }
        let name = lobby_room(&lobby);
        let need = name.len() as u32 + 1;
        let have = unsafe { *len };
        unsafe { *len = need };
        if out.is_null() || have < need {
            return LIMIT_EXCEEDED;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(name.as_ptr(), out as *mut u8, name.len());
            *out.add(name.len()) = 0;
        }
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn is_rtc_room_connected(_h: usize, o: *const LobbyRoomOptions, out: *mut i32) -> i32 {
        if o.is_null() || out.is_null() {
            return INVALID_PARAMETERS;
        }
        let lobby = str_of(unsafe { (*o).LobbyId });
        if !in_room_lobby(&lobby) {
            return NOT_FOUND;
        }
        unsafe { *out = voice::joined(&key(&lobby_room(&lobby))) as i32 };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_lobby_room(_h: usize, _o: usize, cd: usize, cb: usize) -> u64 {
        add_listener(Kind::LobbyRtcConnection, cb, cd, None)
    }
}

#[repr(C)]
struct LobbyRoomDone {
    result: i32,
    client_data: usize,
    lobby: *const c_char,
}

fn lobby_done(cb: usize, cd: usize, r: i32, lobby: &str) {
    let lobby = intern(lobby) as usize;
    later(move || {
        let info = LobbyRoomDone {
            result: r,
            client_data: cd,
            lobby: lobby as *const c_char,
        };
        unsafe { call(cb, &info) };
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn join_lobby_room(_h: usize, o: *const LobbyRoomOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return lobby_done(cb, cd, INVALID_PARAMETERS, "");
        }
        let o = unsafe { &*o };
        let lobby = str_of(o.LobbyId);
        if !in_room_lobby(&lobby) {
            return lobby_done(cb, cd, NOT_FOUND, &lobby);
        }
        lobby_voice_for(&lobby, o.LocalRTCOptions);
        super::lock_sdk(&STATE.lobby_rooms, "eos.rtc.lobby_rooms").remove(&lobby);
        // Join voice now (without waiting for the tick's throttle), but defer the
        // notification callback until EOS_Platform_Tick so callers never see a
        // re-entrant callback before join_lobby_room returns.
        sync_lobby_rooms_now(true);
        lobby_done(cb, cd, SUCCESS, &lobby);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn leave_lobby_room(_h: usize, o: *const LobbyRoomOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return lobby_done(cb, cd, INVALID_PARAMETERS, "");
        }
        let lobby = str_of(unsafe { (*o).LobbyId });
        let Some(lan) = lan() else { return lobby_done(cb, cd, NOT_FOUND, &lobby) };
        let left = voice::leave(lan, &key(&lobby_room(&lobby)));
        if left {
            super::lock_sdk(&STATE.lobby_rooms, "eos.rtc.lobby_rooms").insert(lobby.clone(), false);
            let left_lobby = lobby.clone();
            later(move || fire_lobby_room(&left_lobby, false));
        }
        lobby_done(cb, cd, if left { SUCCESS } else { NOT_FOUND }, &lobby);
    }
}

#[allow(non_snake_case)]
#[repr(C)]
struct LobbyRoomChanged {
    ClientData: usize,
    LobbyId: *const c_char,
    LocalUserId: usize,
    bIsConnected: i32,
    DisconnectReason: i32,
}

fn fire_lobby_room(lobby: &str, connected: bool) {
    let id = intern(lobby);
    for_each_listener(Kind::LobbyRtcConnection, None, |f, cd| {
        let info = LobbyRoomChanged {
            ClientData: cd,
            LobbyId: id,
            LocalUserId: local(),
            bIsConnected: connected as i32,
            DisconnectReason: SUCCESS,
        };
        unsafe { call(f, &info) };
    });
}

/// Lobby rooms follow the lobbies: joined when we're in a lobby (unless the game left
/// its room by hand), left with it.
fn sync_lobby_rooms() {
    // Every tick: looked at four times a second at most.
    {
        let mut last = super::lock_sdk(&STATE.last_sync, "eos.rtc.last");
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250)) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    sync_lobby_rooms_now(false);
}

fn sync_lobby_rooms_now(defer_notify: bool) {
    let Some(lan) = lan() else { return };
    // Only lobbies with a voice room: each joined as the game asked for it.
    let lobbies: Vec<String> = lan
        .my_lobbies("eos.lobby")
        .into_iter()
        .filter(lobby_has_room)
        .map(|l| l.id)
        .collect();
    let mut changes = Vec::new();
    let gone: Vec<String>;
    {
        let mut rooms = super::lock_sdk(&STATE.lobby_rooms, "eos.rtc.lobby_rooms");
        for l in &lobbies {
            if !rooms.contains_key(l) {
                rooms.insert(l.clone(), true);
                changes.push((l.clone(), true));
            }
        }
        gone = rooms
            .keys()
            .filter(|l| !lobbies.contains(l))
            .cloned()
            .collect();
        for l in &gone {
            if rooms.remove(l) == Some(true) {
                changes.push((l.clone(), false));
            }
        }
    }
    if !gone.is_empty() {
        let mut wishes = super::lock_sdk(&STATE.lobby_wishes, "eos.rtc.lobby_wishes");
        for l in &gone {
            wishes.remove(l);
        }
    }
    for (l, join) in changes {
        let room = key(&lobby_room(&l));
        if join {
            let wish = super::lock_sdk(&STATE.lobby_wishes, "eos.rtc.lobby_wishes")
                .get(&l)
                .copied()
                .unwrap_or_default();
            voice::join(lan, &room, !wish.manual_in, !wish.manual_out);
            if wish.muted {
                voice::set_sending(&room, false);
            }
        } else {
            voice::leave(lan, &room);
        }
        if defer_notify {
            later(move || fire_lobby_room(&l, join));
        } else {
            fire_lobby_room(&l, join);
        }
    }
}

// ---- events ----

#[allow(non_snake_case)]
#[repr(C)]
struct ParticipantStatusInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    ParticipantStatus: i32,
    ParticipantMetadataCount: u32,
    ParticipantMetadata: usize,
    bParticipantInBlocklist: i32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct AudioParticipantInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    bSpeaking: i32,
    AudioStatus: i32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct BeforeRenderInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    Buffer: *mut AudioBuffer,
    ParticipantId: usize,
}

#[allow(non_snake_case)]
#[repr(C)]
struct DataReceivedInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    DataLengthBytes: u32,
    Data: *const u8,
    ParticipantId: usize,
}

#[allow(non_snake_case)]
#[repr(C)]
struct DataParticipantInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    DataStatus: i32,
}

pub fn on_event(lan: &Lan, ev: &Event) {
    voice::on_event(lan, ev);
}

/// Runs from EOS_Platform_Tick: room traffic becomes the game's notifications.
pub fn pump(lan: &Lan) {
    sync_lobby_rooms();
    devices_changed();
    voice::pump(lan);
    let me = local();
    for k in voice::rooms() {
        let Some(room) = k.strip_prefix("eos:") else {
            continue;
        };
        let name = intern(room);
        for ev in voice::take(&k) {
            match ev {
                RoomEvent::Joined(p) | RoomEvent::Left(p) => {
                    let joined = matches!(ev, RoomEvent::Joined(_));
                    trace("RTC participant", || format!("{room} {p} joined={joined}"));
                    let puid = ids::puid(p);
                    for_each_listener(Kind::RtcParticipantStatus, Some(room), |f, cd| {
                        let info = ParticipantStatusInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            ParticipantId: puid,
                            ParticipantStatus: if joined { STATUS_JOINED } else { STATUS_LEFT },
                            ParticipantMetadataCount: 0,
                            ParticipantMetadata: 0,
                            bParticipantInBlocklist: 0,
                        };
                        unsafe { call(f, &info) };
                    });
                    if joined {
                        for_each_listener(Kind::RtcDataParticipant, Some(room), |f, cd| {
                            let info = DataParticipantInfo {
                                ClientData: cd,
                                LocalUserId: me,
                                RoomName: name,
                                ParticipantId: puid,
                                DataStatus: DATA_ENABLED,
                            };
                            unsafe { call(f, &info) };
                        });
                    }
                }
                RoomEvent::Speaking(p, speaking) => {
                    for_each_listener(Kind::RtcAudioParticipant, Some(room), |f, cd| {
                        let info = AudioParticipantInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            ParticipantId: ids::puid(p),
                            bSpeaking: speaking as i32,
                            AudioStatus: AUDIO_ENABLED,
                        };
                        unsafe { call(f, &info) };
                    });
                }
                RoomEvent::Audio(p, mut frame) => {
                    let ch = frame.channels.max(1);
                    let mut buffer = AudioBuffer {
                        ApiVersion: 1,
                        Frames: if frame.samples.is_empty() {
                            std::ptr::null_mut()
                        } else {
                            frame.samples.as_mut_ptr()
                        },
                        FramesCount: frame.samples.len() as u32 / ch,
                        SampleRate: frame.rate,
                        Channels: ch,
                    };
                    for_each_listener(Kind::RtcBeforeRender, Some(room), |f, cd| {
                        let info = BeforeRenderInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            Buffer: &mut buffer,
                            ParticipantId: ids::puid(p),
                        };
                        unsafe { call(f, &info) };
                    });
                }
                // The SDK never delivers more; a game's buffer may be sized to it.
                RoomEvent::Data(_, data) if data.len() > MAX_DATA as usize => {}
                RoomEvent::Data(p, data) => {
                    for_each_listener(Kind::RtcData, Some(room), |f, cd| {
                        let info = DataReceivedInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            DataLengthBytes: data.len() as u32,
                            Data: if data.is_empty() {
                                std::ptr::null()
                            } else {
                                data.as_ptr()
                            },
                            ParticipantId: ids::puid(p),
                        };
                        unsafe { call(f, &info) };
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_core::PeerId;
    use std::ffi::CString;
    #[cfg(target_pointer_width = "64")]
    use std::mem::offset_of;

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn layouts_match_the_headers_on_x64() {
        assert_eq!(offset_of!(JoinRoomOptions, Flags), 48);
        assert_eq!(offset_of!(JoinRoomOptions, bManualAudioOutputEnabled), 56);
        assert_eq!(offset_of!(ParticipantStatusInfo, ParticipantStatus), 32);
        assert_eq!(
            offset_of!(ParticipantStatusInfo, bParticipantInBlocklist),
            48
        );
        assert_eq!(offset_of!(BeforeRenderInfo, ParticipantId), 32);
        assert_eq!(offset_of!(DataReceivedInfo, Data), 32);
        assert_eq!(offset_of!(AudioBuffer, SampleRate), 20);
        assert_eq!(size_of::<RoomDone<NoRoomOptions>>(), 48);
        assert_eq!(offset_of!(LobbyRoomChanged, bIsConnected), 24);
        assert_eq!(offset_of!(SendDataOptions, Data), 32);
    }

    fn options(local: usize, room: &CString, token: &CString, url: &CString) -> JoinRoomOptions {
        JoinRoomOptions {
            ApiVersion: 1,
            LocalUserId: local,
            RoomName: room.as_ptr(),
            ClientBaseUrl: url.as_ptr(),
            ParticipantToken: token.as_ptr(),
            ParticipantId: 0,
            Flags: 0,
            bManualAudioInputEnabled: 0,
            bManualAudioOutputEnabled: 0,
        }
    }

    #[test]
    fn two_copies_joining_a_room_by_name_key_the_same_lan_voice_room() {
        let room = CString::new("rallyhere-abc").unwrap();
        let (url, token) = (CString::new("one").unwrap(), CString::new("two").unwrap());
        let (other_url, other_token) = (CString::new("").unwrap(), CString::new("x").unwrap());
        let a = options(ids::puid(PeerId([1; 16])), &room, &token, &url);
        let b = options(ids::puid(PeerId([2; 16])), &room, &other_token, &other_url);
        assert_eq!(
            join_target(&a),
            Some(("rallyhere-abc".to_string(), "eos:rallyhere-abc".to_string()))
        );
        assert_eq!(
            join_target(&a),
            join_target(&b),
            "another user, token and base URL: the same room"
        );
        let none = CString::new("").unwrap();
        assert_eq!(
            join_target(&options(0, &none, &token, &url)),
            None,
            "no room name is refused"
        );
    }

    #[test]
    fn lobby_rooms_are_named_after_the_lobby() {
        assert_eq!(lobby_room("abc"), "abc:peerparty-voice");
    }

    #[test]
    fn room_wish_respects_api_version_and_null() {
        assert_eq!(RoomWish::of(0), RoomWish::default());

        // ApiVersion < 1 returns defaults without reading past ApiVersion.
        #[allow(non_snake_case)]
        #[repr(C)]
        struct LocalRtcOptionsV0 {
            ApiVersion: i32,
        }
        let v0 = LocalRtcOptionsV0 { ApiVersion: 0 };
        assert_eq!(
            RoomWish::of(&v0 as *const LocalRtcOptionsV0 as usize),
            RoomWish::default()
        );

        // Version 1 already includes bLocalAudioDeviceInputStartsMuted (v2 added Reserved).
        let v1 = LocalRtcOptions {
            ApiVersion: 1,
            Flags: 0,
            bUseManualAudioInput: 1,
            bUseManualAudioOutput: 0,
            bLocalAudioDeviceInputStartsMuted: 1,
        };
        let wish1 = RoomWish::of(&v1 as *const LocalRtcOptions as usize);
        assert_eq!(
            wish1,
            RoomWish {
                manual_in: true,
                manual_out: false,
                muted: true
            }
        );

        let v2 = LocalRtcOptions {
            ApiVersion: 2,
            Flags: 0,
            bUseManualAudioInput: 0,
            bUseManualAudioOutput: 1,
            bLocalAudioDeviceInputStartsMuted: 1,
        };
        let wish2 = RoomWish::of(&v2 as *const LocalRtcOptions as usize);
        assert_eq!(
            wish2,
            RoomWish {
                manual_in: false,
                manual_out: true,
                muted: true
            }
        );
    }

    #[test]
    fn rtc_resolve_handles_and_null_option_validation() {
        assert_eq!(unsafe { get_data(0) }, DATA_HANDLE);
        for name in [
            "EOS_RTC_GetAudioInterface",
            "EOS_RTC_GetDataInterface",
            "EOS_RTC_JoinRoom",
            "EOS_RTC_LeaveRoom",
            "EOS_RTC_BlockParticipant",
            "EOS_RTCAudio_SendAudio",
            "EOS_RTCAudio_UpdateSending",
            "EOS_RTCData_SendData",
            "EOS_Lobby_GetRTCRoomName",
            "EOS_Lobby_IsRTCRoomConnected",
            "EOS_RTC_RemoveNotifyParticipantStatusChanged",
            "EOS_RTCAudio_RemoveNotifyParticipantUpdated",
            "EOS_RTCData_RemoveNotifyDataReceived",
        ] {
            assert!(resolve(name).is_some(), "missing {name}");
        }
        assert!(resolve("EOS_RTC_Unknown").is_none());

        assert_eq!(
            unsafe { send_audio(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { send_data(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { old_input_settings(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { old_output_settings(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );

        let mut len = 64u32;
        let mut buf = [0 as c_char; 64];
        assert_eq!(
            unsafe { get_rtc_room_name(0, std::ptr::null(), buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
        let lopt = LobbyRoomOptions {
            ApiVersion: 1,
            LobbyId: c"no-such-lobby".as_ptr(),
            LocalUserId: 0,
            LocalRTCOptions: 0,
        };
        assert_eq!(
            unsafe { get_rtc_room_name(0, &lopt, buf.as_mut_ptr(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { get_rtc_room_name(0, &lopt, buf.as_mut_ptr(), &mut len) },
            NOT_FOUND
        );

        let mut connected = 0i32;
        assert_eq!(
            unsafe { is_rtc_room_connected(0, std::ptr::null(), &mut connected) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { is_rtc_room_connected(0, &lopt, std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { is_rtc_room_connected(0, &lopt, &mut connected) },
            NOT_FOUND
        );
    }

    #[test]
    fn rtc_async_calls_report_invalid_parameters_on_null_options() {
        let _guard = super::super::test_lock();
        use std::sync::atomic::AtomicI32;
        static GOT_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn cb(info: *const super::super::abi::Completion) {
            GOT_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }
        let f = cb as *const () as usize;

        let calls: [fn(usize); 15] = [
            |cb| unsafe { join_room(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { leave_room(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { block_participant(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { update_sending(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { update_receiving(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { update_sending_volume(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { update_receiving_volume(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { update_participant_volume(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { data_sending(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { data_receiving(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { join_lobby_room(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { leave_lobby_room(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { input_settings(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { output_settings(0, std::ptr::null(), 1, cb) },
            |cb| unsafe { platform_user(0, std::ptr::null(), 1, cb) },
        ];
        for run_null in calls {
            GOT_RES.store(-1, Ordering::SeqCst);
            run_null(f);
            super::super::run_later();
            assert_eq!(GOT_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
        }
    }
}
