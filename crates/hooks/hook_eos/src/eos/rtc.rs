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

#![expect(
    non_snake_case,
    reason = "EOS C ABI struct/field names match the official SDK headers"
)]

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

#[path = "rtc_devices_lobby.rs"]
mod devices_lobby;
use devices_lobby::*;
pub use devices_lobby::{on_event, pump};

const LOBBY_ROOM_SUFFIX: &str = ":peerparty-voice";
/// EOS_RTCDATA_MAX_PACKET_SIZE.
const MAX_DATA: u32 = 1170;
const AUDIO_ENABLED: i32 = 1;
const DATA_ENABLED: i32 = 1;
const STATUS_JOINED: i32 = 0;
const STATUS_LEFT: i32 = 1;
/// Fake interface handles: every RTCAudio / RTCData function is PeerParty's, so the
/// SDK never sees them.
const AUDIO_HANDLE: usize = 0x5050_A0D0;
const DATA_HANDLE: usize = 0x5050_DA7A;

/// Process-global EOS RTC / lobby voice state and cached device info pointers.
///
/// # Lock ordering
/// `lobby_rooms`, `lobby_wishes`, `kept`, and `last_sync` are leaf locks, never nested with
/// each other and never held while invoking voice backend calls or game callbacks.
/// `lobby_voice`, `local`, and `devices_seen` are lock-free atomics; `audio_init` runs once
/// via `Once`.
type KeptHandleKey = (bool, String, String, bool);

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
    kept: LazyLock<Mutex<HashMap<KeptHandleKey, usize>>>,
    devices_seen: std::sync::atomic::AtomicU64,
    last_sync: Mutex<Option<std::time::Instant>>,
}

impl RtcState {
    const fn new() -> Self {
        Self {
            lobby_voice: AtomicBool::new(false),
            lobby_rooms: LazyLock::new(|| Mutex::new("eos.rtc.lobby_rooms", HashMap::new())),
            local: AtomicUsize::new(0),
            lobby_wishes: LazyLock::new(|| Mutex::new("eos.rtc.lobby_wishes", HashMap::new())),
            audio_init: std::sync::Once::new(),
            kept: LazyLock::new(|| Mutex::new("eos.rtc.kept", HashMap::new())),
            devices_seen: std::sync::atomic::AtomicU64::new(0),
            last_sync: Mutex::new("eos.rtc.last", None),
        }
    }
}

static STATE: RtcState = RtcState::new();

fn key(room: &str) -> String {
    format!("eos:{room}")
}

/// Builds `"eos:{room}"` in a stack `[u8; 64]` buffer for rooms up to 60 valid
/// UTF-8 bytes, falling back to an owned lossy `String` otherwise.
fn with_key_bytes<R>(room: &[u8], f: impl FnOnce(&str) -> R) -> R {
    let mut buf = [0u8; 64];
    if let Some(prefix) = buf.get_mut(..4) {
        prefix.copy_from_slice(b"eos:");
    }
    if let Some(end) = 4usize.checked_add(room.len())
        && let Some(dst) = buf.get_mut(4..end)
    {
        dst.copy_from_slice(room);
        if let Some(slice) = buf.get(..end)
            && let Ok(k) = std::str::from_utf8(slice)
        {
            return f(k);
        }
    }
    let lossy = String::from_utf8_lossy(room);
    f(&key(&lossy))
}

fn with_key<R>(room: &str, f: impl FnOnce(&str) -> R) -> R {
    with_key_bytes(room.as_bytes(), f)
}

/// Runs `f` with the `"eos:{room}"` room key for a game-supplied C string pointer,
/// avoiding a heap `String` allocation for readable rooms up to 60 valid UTF-8 bytes.
fn with_room_cstr<R>(p: *const c_char, f: impl FnOnce(&str) -> R) -> R {
    if p.is_null() {
        return f("eos:");
    }
    let mut buf = [0u8; 64];
    if let Some(prefix) = buf.get_mut(..4) {
        prefix.copy_from_slice(b"eos:");
    }
    let mut cur = p as usize;
    let mut len = 0usize;
    if let Some(mut end) = crate::sys::win::readable_end(cur) {
        while len < 60 {
            if cur >= end {
                let Some(next_end) = crate::sys::win::readable_end(cur) else {
                    break;
                };
                end = next_end;
                if cur >= end {
                    break;
                }
            }
            // SAFETY: `cur` lies strictly below `readable_end(cur)` in a committed readable region.
            let b = unsafe { (cur as *const u8).read() };
            if b == 0 {
                if let Some(slice) = buf.get(..4 + len)
                    && let Ok(k) = std::str::from_utf8(slice)
                {
                    return f(k);
                }
                break;
            }
            if let Some(dst) = buf.get_mut(4 + len) {
                *dst = b;
            }
            len += 1;
            let Some(next_cur) = cur.checked_add(1) else {
                break;
            };
            cur = next_cur;
        }
    }
    let room = str_of(p);
    with_key(&room, f)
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
    // SAFETY: `p` is a game-supplied C string pointer; `ids::text` handles null and validates UTF-8.
    unsafe { text(p) }.unwrap_or_default()
}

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
        // SAFETY: Non-null `options` points to an EOS `LocalRTCOptions` starting with `ApiVersion`.
        let api_version = unsafe { std::ptr::addr_of!((*ptr).ApiVersion).read() };
        if api_version < 1 {
            return RoomWish::default();
        }
        // SAFETY: `api_version >= 1` guarantees all three audio flags are present in the struct.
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
pub(crate) fn lobby_voice() {
    if !STATE.lobby_voice.swap(true, Ordering::Relaxed) {
        log_once("lobby voice rooms on");
    }
}

/// Lobby attribute key marking that a lobby creator enabled a voice room.
pub(crate) const FLAG_RTC: &str = "\u{1}eos:rtc";

/// Whether a lobby has a voice room (its creator asked for one).
pub(crate) fn has_rtc_room(l: &peerparty_core::Lobby) -> bool {
    l.attr(FLAG_RTC).is_some()
}

/// Whether a lobby has a voice room: its creator asked for one (kept with the lobby, so
/// every member's PC knows).
fn lobby_has_room(lobby: &peerparty_core::Lobby) -> bool {
    has_rtc_room(lobby)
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
    // SAFETY: `o` was checked non-null above and points to a game-supplied `RoomOptions`.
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
        // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
        unsafe { call(cb, &info) };
    });
}

// ---- EOS_RTC ----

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
#[cfg(test)]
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
        // SAFETY: `o` was checked non-null above and points to a `JoinRoomOptions`.
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        if room.is_empty() {
            return complete(cb, cd, INVALID_PARAMETERS, o.LocalUserId, "", NoRoomOptions { count: 0, options: 0 });
        }
        STATE.local.store(o.LocalUserId, Ordering::Relaxed);
        with_key(&room, |k| {
            voice::join(lan, k, o.bManualAudioInputEnabled == 0, o.bManualAudioOutputEnabled == 0);
        });
        trace("EOS_RTC_JoinRoom", || format!("{room} flags={:#x}", o.Flags));
        complete(cb, cd, SUCCESS, o.LocalUserId, &room, NoRoomOptions { count: 0, options: 0 });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn leave_room(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) {
        let Some((local, room)) = room_of(o) else {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", ());
        };
        let left = lan().is_some_and(|l| with_key(&room, |k| voice::leave(l, k)));
        complete(cb, cd, if left { SUCCESS } else { NOT_FOUND }, local, &room, ());
    }
}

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
        // SAFETY: `o` was checked non-null above and points to a `BlockOptions`.
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let r = match ids::peer_of_puid(o.ParticipantId) {
            Some(p) if with_key(&room, |k| voice::set_blocked(k, p, o.bBlocked != 0)) => SUCCESS,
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
            // SAFETY: `cb` is a registered listener (checked by `replay_members`) and `info` lives for the call.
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
    let members = with_key(&room, voice::members);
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

#[repr(C)]
struct AudioBuffer {
    ApiVersion: i32,
    Frames: *mut i16,
    FramesCount: u32,
    SampleRate: u32,
    Channels: u32,
}

#[repr(C)]
struct SendAudioOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    Buffer: *const AudioBuffer,
}

thread_local! {
    static SEND_AUDIO_BUF: std::cell::RefCell<Vec<i16>> = const { std::cell::RefCell::new(Vec::new()) };
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_audio(_h: usize, o: *const SendAudioOptions) -> i32 {
        let (Some(lan), false) = (lan(), o.is_null()) else { return INVALID_PARAMETERS };
        // SAFETY: `o` was checked non-null above and points to a `SendAudioOptions`.
        let o = unsafe { &*o };
        if o.Buffer.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o.Buffer` was checked non-null above and points to an `AudioBuffer`.
        let b = unsafe { &*o.Buffer };
        if b.Frames.is_null() || b.FramesCount == 0 || b.Channels == 0 || b.SampleRate == 0 {
            return INVALID_PARAMETERS;
        }
        const MAX_AUDIO_SAMPLES: usize = 1 << 20;
        const MAX_RETAINED_SAMPLES: usize = 8192;
        let Some(n) = (b.FramesCount as usize).checked_mul(b.Channels as usize) else {
            return INVALID_PARAMETERS;
        };
        if n > MAX_AUDIO_SAMPLES {
            return INVALID_PARAMETERS;
        }
        let sent = SEND_AUDIO_BUF.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                let mut samples = std::mem::take(&mut *slot);
                samples.resize(n, 0);
                // SAFETY: `b.Frames` is non-null and `n` is checked against `MAX_AUDIO_SAMPLES`.
                if !unsafe { crate::sys::ffi::copy_from_unaligned(b.Frames, &mut samples) } {
                    if samples.capacity() <= MAX_RETAINED_SAMPLES {
                        *slot = samples;
                    }
                    return None;
                }
                let f = Frame { rate: b.SampleRate, channels: b.Channels, samples };
                let ok = with_room_cstr(o.RoomName, |k| voice::send_audio(lan, k, &f));
                if f.samples.capacity() <= MAX_RETAINED_SAMPLES {
                    *slot = f.samples;
                }
                Some(ok)
            } else {
                // SAFETY: `b.Frames` is non-null and `n` is checked against `MAX_AUDIO_SAMPLES`.
                let samples = unsafe {
                    crate::sys::ffi::read_unaligned_vec(b.Frames, n, MAX_AUDIO_SAMPLES)
                }?;
                let f = Frame { rate: b.SampleRate, channels: b.Channels, samples };
                Some(with_room_cstr(o.RoomName, |k| voice::send_audio(lan, k, &f)))
            }
        });
        match sent {
            Some(true) => SUCCESS,
            Some(false) => NOT_FOUND,
            None => INVALID_PARAMETERS,
        }
    }
}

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
        // SAFETY: `o` was checked non-null above and points to a `StatusOptions`.
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = with_key(&room, |k| voice::set_sending(k, o.Status == AUDIO_ENABLED));
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, o.Status);
    }
}

/// UpdateReceiving (audio) and RTCData's UpdateReceiving share this layout.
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
        // SAFETY: `o` was checked non-null above and points to a `ReceivingOptions`.
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let peer = ids::peer_of_puid(o.ParticipantId);
        let ok = (o.ParticipantId == 0 || peer.is_some())
            && with_key(&room, |k| voice::set_receiving(k, peer, o.bEnabled != 0));
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, PeerFlag { peer: o.ParticipantId, flag: o.bEnabled });
    }
}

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
        update_volume(o, cd, cb, voice::set_sending_volume);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn update_receiving_volume(_h: usize, o: *const VolumeOptions, cd: usize, cb: usize) {
        update_volume(o, cd, cb, |room, v| voice::set_volume(room, None, v));
    }
}

fn update_volume(o: *const VolumeOptions, cd: usize, cb: usize, set: impl Fn(&str, f32) -> bool) {
    if o.is_null() {
        return complete(cb, cd, INVALID_PARAMETERS, 0, "", 0f32);
    }
    // SAFETY: `o` was checked non-null above and points to a `VolumeOptions`.
    let o = unsafe { &*o };
    let room = str_of(o.RoomName);
    let ok = with_key(&room, |k| set(k, o.Volume));
    complete(
        cb,
        cd,
        if ok { SUCCESS } else { NOT_FOUND },
        o.LocalUserId,
        &room,
        o.Volume,
    );
}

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
        // SAFETY: `o` was checked non-null above and points to a `ParticipantVolumeOptions`.
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = ids::peer_of_puid(o.ParticipantId)
            .is_some_and(|p| with_key(&room, |k| voice::set_volume(k, Some(p), o.Volume)));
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

#[cfg(test)]
#[path = "rtc_tests.rs"]
mod tests;
