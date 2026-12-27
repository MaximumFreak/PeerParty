//! JSON API dispatcher for Agora's `CallIrisApi` entry point.

use std::ffi::c_void;

use peerparty_hook_rt::util::json::Json;

#[cfg(target_arch = "x86_64")]
use crate::voice;
use crate::voice::Choice;
use crate::{log, log_throttled};

use super::state::{
    AgoraState, ChannelState, MAX_CHANNELS, MAX_DATA_STREAMS, MAX_SPATIAL_REMOTES, PendingEvent,
    PendingVoiceOps, account_uid, encode_hello, encode_mute_audio, encode_stream_msg,
    ensure_pump_started, events, peer_uid,
};

/// Strips the Terra-generated trailing `_<7-hex>` overload hash from an Iris API name
/// (e.g. `"RtcEngine_joinChannel_cdbb747"` -> `"RtcEngine_joinChannel"`).
pub fn normalize_api_name(raw: &str) -> &str {
    if let Some((prefix, suffix)) = raw.rsplit_once('_')
        && suffix.len() == 7
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return prefix;
    }
    raw
}

fn ok_json() -> String {
    r#"{"result":0}"#.to_string()
}

fn int_result(code: i32) -> String {
    Json::obj(vec![("result", Json::int(i64::from(code)))]).to_string()
}

fn parse_vec3(val: &Json) -> Option<[f32; 3]> {
    let Json::Arr(items) = val else {
        return None;
    };
    if items.len() < 3 {
        return None;
    }
    Some([
        items[0].as_f64()? as f32,
        items[1].as_f64()? as f32,
        items[2].as_f64()? as f32,
    ])
}

fn resolve_local_uid(st: &AgoraState, req_uid: u32, user_account: &str) -> u32 {
    if req_uid != 0 {
        return req_uid;
    }
    if !user_account.is_empty() {
        return account_uid(user_account);
    }
    if st.local_uid != 0 {
        return st.local_uid;
    }
    if !st.local_user_account.is_empty() {
        return account_uid(&st.local_user_account);
    }
    if let Some(lan) = crate::net::lan() {
        return peer_uid(lan.me());
    }
    1001
}

/// Handles read-only device enumeration/info APIs that do not touch `STATE`.
/// Must be called before locking `STATE` so `voice::snapshot()` runs outside the lock.
#[cfg(target_arch = "x86_64")]
pub fn handle_snapshot_api(raw_event: &str) -> Option<(i32, String)> {
    match normalize_api_name(raw_event) {
        "AudioDeviceManager_enumeratePlaybackDevices" => Some(device_list_json(true, "Speaker")),
        "AudioDeviceManager_enumerateRecordingDevices" => {
            Some(device_list_json(false, "Microphone"))
        }
        "AudioDeviceManager_getPlaybackDefaultDevice"
        | "AudioDeviceManager_getPlaybackDeviceInfo"
        | "AudioDeviceManager_getPlaybackDevice" => Some(default_device_json(true, "Speaker")),
        "AudioDeviceManager_getRecordingDefaultDevice"
        | "AudioDeviceManager_getRecordingDeviceInfo"
        | "AudioDeviceManager_getRecordingDevice" => Some(default_device_json(false, "Microphone")),
        _ => None,
    }
}

/// Handles a single `CallIrisApi` invocation while holding `STATE`.
/// Returns `(return_code, result_json, events_to_fire_after_unlock, voice_ops_to_flush_after_unlock)`.
pub fn handle_call(
    st: &mut AgoraState,
    engine_ptr: usize,
    raw_event: &str,
    data_str: &str,
    buffers: &[*mut c_void],
    buffer_lengths: &[u32],
) -> (i32, String, Vec<PendingEvent>, PendingVoiceOps) {
    let api = normalize_api_name(raw_event);
    let doc = Json::parse(data_str).unwrap_or(Json::Null);
    let mut out_events = Vec::new();
    let mut out_ops = PendingVoiceOps::default();

    if let Some(res) = handle_engine_lifecycle(
        st,
        engine_ptr,
        api,
        &doc,
        buffers,
        &mut out_events,
        &mut out_ops,
    ) {
        return (res.0, res.1, out_events, out_ops);
    }
    if let Some(res) = handle_channel_join_leave(st, api, &doc, &mut out_events, &mut out_ops) {
        return (res.0, res.1, out_events, out_ops);
    }
    if let Some(res) = handle_media_and_streams(
        st,
        api,
        &doc,
        buffers,
        buffer_lengths,
        &mut out_events,
        &mut out_ops,
    ) {
        return (res.0, res.1, out_events, out_ops);
    }
    if let Some(res) = handle_audio_device(st, api, &doc, &mut out_ops) {
        return (res.0, res.1, out_events, out_ops);
    }
    if let Some(res) = handle_spatial(st, api, &doc) {
        return (res.0, res.1, out_events, out_ops);
    }

    log_throttled!(8, |n| log!("agora: unhandled Iris API '{api}' (#{n})"));
    (0, ok_json(), out_events, out_ops)
}

fn handle_engine_lifecycle(
    st: &mut AgoraState,
    engine_ptr: usize,
    api: &str,
    doc: &Json,
    buffers: &[*mut c_void],
    out_events: &mut Vec<PendingEvent>,
    out_ops: &mut PendingVoiceOps,
) -> Option<(i32, String)> {
    match api {
        "RtcEngine_getNativeHandle" => {
            let res = Json::obj(vec![("result", Json::u64(engine_ptr as u64))]).to_string();
            Some((0, res))
        }
        "RtcEngine_initialize" => {
            let ctx = doc.get("context");
            if let Some(app_id) = ctx.get_str("appId").or_else(|| doc.get_str("appId")) {
                st.app_id = app_id.to_string();
            }
            if let Some(profile) = ctx
                .get("channelProfile")
                .as_i64()
                .or_else(|| doc.get("channelProfile").as_i64())
            {
                st.channel_profile = profile as i32;
            }
            st.initialized = true;
            ensure_pump_started();
            log!("agora: engine initialized (profile={})", st.channel_profile);
            Some((0, ok_json()))
        }
        "RtcEngine_release" => {
            out_ops.leaves.extend(st.reset());
            out_ops.stop_pump = true;
            log!("agora: engine released");
            Some((0, ok_json()))
        }
        "RtcEngine_registerEventHandler" => {
            if let Some(&handle_ptr) = buffers.first() {
                let key = handle_ptr as usize;
                if st.event_handler_handles.contains_key(&key) {
                    st.active_event_handlers.insert(key);
                }
            }
            Some((0, ok_json()))
        }
        "RtcEngine_unregisterEventHandler" => {
            if let Some(&handle_ptr) = buffers.first() {
                let key = handle_ptr as usize;
                st.active_event_handlers.remove(&key);
            } else {
                st.active_event_handlers.clear();
            }
            Some((0, ok_json()))
        }
        "RtcEngine_getVersion" => {
            let res = Json::obj(vec![
                ("result", Json::str("4.5.0")),
                ("build", Json::int(4500)),
            ])
            .to_string();
            Some((0, res))
        }
        "RtcEngine_getErrorDescription" => {
            let res = Json::obj(vec![("result", Json::str("No error"))]).to_string();
            Some((0, res))
        }
        "RtcEngine_getConnectionState" => {
            let connected = st
                .primary_channel
                .as_ref()
                .is_some_and(|c| st.channels.contains_key(c));
            Some((0, int_result(if connected { 3 } else { 1 })))
        }
        "RtcEngineEx_getConnectionStateEx" => {
            let cid = doc
                .get("connection")
                .get_str("channelId")
                .unwrap_or_default();
            let connected = st.channels.contains_key(cid);
            Some((0, int_result(if connected { 3 } else { 1 })))
        }
        "RtcEngine_registerLocalUserAccount" => {
            let acc = doc.get_str("userAccount").unwrap_or_default().to_string();
            let uid = account_uid(&acc);
            st.local_user_account = acc.clone();
            st.local_uid = uid;
            out_events.push(PendingEvent {
                name: events::ON_LOCAL_USER_REGISTERED,
                data: Json::obj(vec![
                    ("uid", Json::u64(u64::from(uid))),
                    ("userAccount", Json::str(&acc)),
                ])
                .to_string(),
                pinned_bytes: None,
            });
            Some((0, ok_json()))
        }
        "RtcEngine_getUserInfoByUserAccount" => {
            let acc = doc.get_str("userAccount").unwrap_or_default();
            let uid = if acc == st.local_user_account && st.local_uid != 0 {
                st.local_uid
            } else {
                account_uid(acc)
            };
            let res = Json::obj(vec![
                ("result", Json::int(0)),
                (
                    "userInfo",
                    Json::obj(vec![
                        ("uid", Json::u64(u64::from(uid))),
                        ("userAccount", Json::str(acc)),
                    ]),
                ),
            ])
            .to_string();
            Some((0, res))
        }
        "RtcEngine_getUserInfoByUid" => {
            let uid = doc.get_u64("uid").unwrap_or(0) as u32;
            let acc = if uid == st.local_uid && !st.local_user_account.is_empty() {
                st.local_user_account.clone()
            } else {
                st.channels
                    .values()
                    .find_map(|c| c.peer_accounts.get(&uid).cloned())
                    .unwrap_or_else(|| uid.to_string())
            };
            let res = Json::obj(vec![
                ("result", Json::int(0)),
                (
                    "userInfo",
                    Json::obj(vec![
                        ("uid", Json::u64(u64::from(uid))),
                        ("userAccount", Json::str(&acc)),
                    ]),
                ),
            ])
            .to_string();
            Some((0, res))
        }
        _ => None,
    }
}

fn handle_channel_join_leave(
    st: &mut AgoraState,
    api: &str,
    doc: &Json,
    out_events: &mut Vec<PendingEvent>,
    out_ops: &mut PendingVoiceOps,
) -> Option<(i32, String)> {
    match api {
        "RtcEngine_joinChannel"
        | "RtcEngine_joinChannelWithUserAccount"
        | "RtcEngineEx_joinChannelEx"
        | "RtcEngineEx_joinChannelWithUserAccountEx" => {
            let is_ex = api.starts_with("RtcEngineEx_");
            let conn = doc.get("connection");
            let channel_id = conn
                .get_str("channelId")
                .or_else(|| doc.get_str("channelId"))
                .or_else(|| doc.get_str("channelName"))
                .unwrap_or("default")
                .to_string();
            if st.channels.contains_key(&channel_id) || st.channels.len() >= MAX_CHANNELS {
                return Some((-17, int_result(-17)));
            }
            let req_uid = conn
                .get_u64("localUid")
                .or_else(|| doc.get_u64("uid"))
                .unwrap_or(0) as u32;
            let user_account = doc
                .get_str("userAccount")
                .map(String::from)
                .unwrap_or_else(|| st.local_user_account.clone());
            let local_uid = resolve_local_uid(st, req_uid, &user_account);

            let opts = doc.get("options");
            let role = opts
                .get("clientRoleType")
                .as_i64()
                .map(|v| v as i32)
                .unwrap_or(st.client_role);
            let mut ch =
                ChannelState::new(channel_id.clone(), local_uid, user_account.clone(), role);
            if opts.get_bool("publishMicrophoneTrack") == Some(false) {
                ch.local_audio_muted = true;
            }
            if opts.get_bool("autoSubscribeAudio") == Some(false) {
                ch.all_remote_muted = true;
            }

            let room_name = ch.room_name.clone();
            let conn_json = ch.connection_json();
            let hello = encode_hello(local_uid, &user_account);
            out_ops.joins.push((room_name, hello));

            if !is_ex {
                st.primary_channel = Some(channel_id.clone());
            }
            st.channels.insert(channel_id.clone(), ch);
            st.sync_room_audio(&channel_id);
            log!(
                "agora: joined channel '{}' as uid {}",
                channel_id,
                local_uid
            );

            out_events.push(PendingEvent {
                name: events::ON_CONNECTION_STATE_CHANGED,
                data: Json::obj(vec![
                    ("connection", conn_json.clone()),
                    ("state", Json::int(2)),  // CONNECTING
                    ("reason", Json::int(0)), // CONNECTING
                ])
                .to_string(),
                pinned_bytes: None,
            });
            out_events.push(PendingEvent {
                name: events::ON_CONNECTION_STATE_CHANGED,
                data: Json::obj(vec![
                    ("connection", conn_json.clone()),
                    ("state", Json::int(3)),  // CONNECTED
                    ("reason", Json::int(1)), // JOIN_SUCCESS
                ])
                .to_string(),
                pinned_bytes: None,
            });
            out_events.push(PendingEvent {
                name: events::ON_LOCAL_AUDIO_STATE_CHANGED,
                data: Json::obj(vec![
                    ("connection", conn_json.clone()),
                    ("state", Json::int(1)), // RECORDING
                    ("reason", Json::int(0)),
                ])
                .to_string(),
                pinned_bytes: None,
            });
            out_events.push(PendingEvent {
                name: events::ON_JOIN_CHANNEL_SUCCESS,
                data: Json::obj(vec![("connection", conn_json), ("elapsed", Json::int(1))])
                    .to_string(),
                pinned_bytes: None,
            });
            Some((0, ok_json()))
        }
        "RtcEngine_leaveChannel"
        | "RtcEngineEx_leaveChannelEx"
        | "RtcEngineEx_leaveChannelWithUserAccountEx" => {
            let cid = doc
                .get("connection")
                .get_str("channelId")
                .or_else(|| doc.get_str("channelId"))
                .map(String::from)
                .or_else(|| st.primary_channel.clone());
            if let Some(cid) = cid
                && let Some(ch) = st.channels.remove(&cid)
            {
                if st.primary_channel.as_deref() == Some(cid.as_str()) {
                    st.primary_channel = None;
                }
                out_ops.leaves.push(ch.room_name.clone());
                let dur = ch.joined_at.elapsed().as_secs() as u32;
                let conn_json = ch.connection_json();
                log!("agora: left channel '{}'", cid);
                out_events.push(PendingEvent {
                    name: events::ON_LEAVE_CHANNEL,
                    data: Json::obj(vec![
                        ("connection", conn_json.clone()),
                        (
                            "stats",
                            Json::obj(vec![
                                ("duration", Json::u64(u64::from(dur))),
                                ("userCount", Json::u64((ch.peers.len() + 1) as u64)),
                            ]),
                        ),
                    ])
                    .to_string(),
                    pinned_bytes: None,
                });
                out_events.push(PendingEvent {
                    name: events::ON_CONNECTION_STATE_CHANGED,
                    data: Json::obj(vec![
                        ("connection", conn_json),
                        ("state", Json::int(1)),  // DISCONNECTED
                        ("reason", Json::int(5)), // LEAVE_CHANNEL
                    ])
                    .to_string(),
                    pinned_bytes: None,
                });
            }
            Some((0, ok_json()))
        }
        _ => None,
    }
}

fn handle_media_and_streams(
    st: &mut AgoraState,
    api: &str,
    doc: &Json,
    buffers: &[*mut c_void],
    buffer_lengths: &[u32],
    out_events: &mut Vec<PendingEvent>,
    out_ops: &mut PendingVoiceOps,
) -> Option<(i32, String)> {
    match api {
        "RtcEngine_enableAudio" => {
            st.audio_enabled = true;
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "RtcEngine_disableAudio" => {
            st.audio_enabled = false;
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "RtcEngine_enableLocalAudio" => {
            st.local_audio_enabled = doc.get_bool("enabled").unwrap_or(true);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "RtcEngine_muteLocalAudioStream" | "RtcEngineEx_muteLocalAudioStreamEx" => {
            let muted = doc.get_bool("mute").unwrap_or(false);
            let cid = target_channel_id(st, doc);
            if let Some(cid) = cid
                && let Some(ch) = st.channels.get_mut(&cid)
            {
                ch.local_audio_muted = muted;
                let pkt = encode_mute_audio(ch.local_uid, muted);
                out_ops.sends.push((ch.room_name.clone(), pkt));
                st.sync_room_audio(&cid);
            }
            Some((0, ok_json()))
        }
        "RtcEngine_muteAllRemoteAudioStreams" | "RtcEngineEx_muteAllRemoteAudioStreamsEx" => {
            let muted = doc.get_bool("mute").unwrap_or(false);
            let cid = target_channel_id(st, doc);
            if let Some(cid) = cid
                && let Some(ch) = st.channels.get_mut(&cid)
            {
                ch.all_remote_muted = muted;
                st.sync_room_audio(&cid);
            }
            Some((0, ok_json()))
        }
        "RtcEngine_muteRemoteAudioStream" | "RtcEngineEx_muteRemoteAudioStreamEx" => {
            let uid = doc.get_u64("uid").unwrap_or(0) as u32;
            let muted = doc.get_bool("mute").unwrap_or(false);
            let cid = target_channel_id(st, doc);
            if let Some(cid) = cid
                && let Some(ch) = st.channels.get_mut(&cid)
            {
                if muted {
                    if ch.muted_uids.len() < MAX_SPATIAL_REMOTES || ch.muted_uids.contains(&uid) {
                        ch.muted_uids.insert(uid);
                    }
                } else {
                    ch.muted_uids.remove(&uid);
                }
                st.sync_room_audio(&cid);
            }
            Some((0, ok_json()))
        }
        "RtcEngine_adjustRecordingSignalVolume" => {
            if let Some(v) = doc.get("volume").as_i64() {
                st.recording_volume = (v as i32).clamp(0, 400);
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        "RtcEngine_muteRecordingSignal" | "RtcEngineEx_muteRecordingSignalEx" => {
            st.recording_muted = doc.get_bool("mute").unwrap_or(false);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "RtcEngine_adjustPlaybackSignalVolume" => {
            if let Some(v) = doc.get("volume").as_i64() {
                st.playback_volume = (v as i32).clamp(0, 400);
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        "RtcEngine_adjustUserPlaybackSignalVolume"
        | "RtcEngineEx_adjustUserPlaybackSignalVolumeEx" => {
            let uid = doc.get_u64("uid").unwrap_or(0) as u32;
            let vol = doc.get("volume").as_i64().unwrap_or(100).clamp(0, 400) as f32 / 100.0;
            let cid = target_channel_id(st, doc);
            if let Some(cid) = cid
                && let Some(ch) = st.channels.get_mut(&cid)
            {
                if ch.user_volumes.len() < MAX_SPATIAL_REMOTES || ch.user_volumes.contains_key(&uid)
                {
                    ch.user_volumes.insert(uid, vol);
                }
                st.sync_room_audio(&cid);
            }
            Some((0, ok_json()))
        }
        "RtcEngine_enableAudioVolumeIndication" => {
            let interval = doc.get("interval").as_i64().unwrap_or(0) as i32;
            st.volume_indication_ms = interval.max(0);
            Some((0, ok_json()))
        }
        "RtcEngine_setChannelProfile" => {
            if let Some(p) = doc.get("profile").as_i64() {
                st.channel_profile = p as i32;
            }
            Some((0, ok_json()))
        }
        "RtcEngine_setClientRole" => {
            let new_role = doc.get("role").as_i64().unwrap_or(1) as i32;
            let old_role = st.client_role;
            st.client_role = new_role;
            if let Some(cid) = st.primary_channel.clone()
                && let Some(ch) = st.channels.get_mut(&cid)
            {
                ch.client_role = new_role;
                let conn = ch.connection_json();
                st.sync_room_audio(&cid);
                out_events.push(PendingEvent {
                    name: events::ON_CLIENT_ROLE_CHANGED,
                    data: Json::obj(vec![
                        ("connection", conn),
                        ("oldRole", Json::int(i64::from(old_role))),
                        ("newRole", Json::int(i64::from(new_role))),
                        (
                            "newRoleOptions",
                            Json::obj(vec![("audienceLatencyLevel", Json::int(1))]),
                        ),
                    ])
                    .to_string(),
                    pinned_bytes: None,
                });
            }
            Some((0, ok_json()))
        }
        "RtcEngine_updateChannelMediaOptions" | "RtcEngineEx_updateChannelMediaOptionsEx" => {
            let opts = doc.get("options");
            if let Some(cid) = target_channel_id(st, doc)
                && let Some(ch) = st.channels.get_mut(&cid)
            {
                if let Some(pub_mic) = opts.get_bool("publishMicrophoneTrack") {
                    ch.local_audio_muted = !pub_mic;
                }
                if let Some(auto_sub) = opts.get_bool("autoSubscribeAudio") {
                    ch.all_remote_muted = !auto_sub;
                }
                if let Some(role) = opts.get("clientRoleType").as_i64() {
                    ch.client_role = role as i32;
                }
                st.sync_room_audio(&cid);
            }
            Some((0, ok_json()))
        }
        "RtcEngine_enableSpatialAudio" => {
            st.spatial.enabled = doc.get_bool("enabled").unwrap_or(true);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "RtcEngine_createDataStream" | "RtcEngineEx_createDataStreamEx" => {
            let cid = target_channel_id(st, doc);
            let stream_id = if let Some(cid) = cid
                && let Some(ch) = st.channels.get_mut(&cid)
            {
                let id = ch.next_stream_id;
                if ch.next_stream_id < MAX_DATA_STREAMS {
                    ch.next_stream_id += 1;
                }
                id
            } else {
                1
            };
            let res = Json::obj(vec![
                ("result", Json::int(0)),
                ("streamId", Json::int(i64::from(stream_id))),
            ])
            .to_string();
            Some((0, res))
        }
        "RtcEngine_sendStreamMessage" | "RtcEngineEx_sendStreamMessageEx" => {
            let stream_id = doc.get("streamId").as_i64().unwrap_or(1) as i32;
            let requested = doc
                .get_u64("length")
                .map(|v| v as usize)
                .or_else(|| buffer_lengths.first().map(|&v| v as usize))
                .unwrap_or(0);
            let len = buffer_lengths
                .first()
                .map_or(requested, |&v| requested.min(v as usize));
            if let Some(cid) = target_channel_id(st, doc)
                && let Some(ch) = st.channels.get(&cid)
                && let Some(&ptr) = buffers.first()
                && !ptr.is_null()
                && len > 0
                && len <= super::state::MAX_STREAM_MSG_LEN
                && crate::sys::read::readable(ptr as usize, len)
            {
                // SAFETY: `buffers[0]` is a readable byte buffer passed by the game to
                // `CallIrisApi`, clamped to `buffer_lengths[0]` when provided.
                let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
                let sent_ts = st.start_time.elapsed().as_millis() as u64;
                let pkt = encode_stream_msg(stream_id, sent_ts, slice);
                out_ops.sends.push((ch.room_name.clone(), pkt));
            }
            Some((0, ok_json()))
        }
        _ => None,
    }
}

#[cfg(target_arch = "x86_64")]
fn device_list_json(is_output: bool, type_name: &str) -> (i32, String) {
    let snap = voice::snapshot();
    let list = if is_output {
        &snap.output.list
    } else {
        &snap.input.list
    };
    let arr: Vec<Json> = list
        .iter()
        .map(|ep| {
            Json::obj(vec![
                ("deviceId", Json::str(&ep.id)),
                ("deviceName", Json::str(&ep.name)),
                ("deviceTypeName", Json::str(type_name)),
            ])
        })
        .collect();
    (0, Json::obj(vec![("result", Json::Arr(arr))]).to_string())
}

#[cfg(target_arch = "x86_64")]
fn default_device_json(is_output: bool, type_name: &str) -> (i32, String) {
    let (id, name) = default_device_info(is_output);
    let res = Json::obj(vec![
        ("result", Json::int(0)),
        ("deviceId", Json::str(&id)),
        ("deviceName", Json::str(&name)),
        ("deviceTypeName", Json::str(type_name)),
    ])
    .to_string();
    (0, res)
}

fn handle_audio_device(
    st: &mut AgoraState,
    api: &str,
    doc: &Json,
    out_ops: &mut PendingVoiceOps,
) -> Option<(i32, String)> {
    match api {
        "AudioDeviceManager_setPlaybackDevice" => {
            if let Some(id) = doc.get_str("deviceId") {
                out_ops.device_choices.push((
                    true,
                    if id.is_empty() {
                        Choice::System
                    } else {
                        Choice::Device(id.to_string())
                    },
                ));
            }
            Some((0, ok_json()))
        }
        "AudioDeviceManager_setRecordingDevice" => {
            if let Some(id) = doc.get_str("deviceId") {
                out_ops.device_choices.push((
                    false,
                    if id.is_empty() {
                        Choice::System
                    } else {
                        Choice::Device(id.to_string())
                    },
                ));
            }
            Some((0, ok_json()))
        }
        "AudioDeviceManager_followSystemPlaybackDevice" => {
            if doc.get_bool("enable").unwrap_or(true) {
                out_ops.device_choices.push((true, Choice::System));
            }
            Some((0, ok_json()))
        }
        "AudioDeviceManager_followSystemRecordingDevice" => {
            if doc.get_bool("enable").unwrap_or(true) {
                out_ops.device_choices.push((false, Choice::System));
            }
            Some((0, ok_json()))
        }
        "AudioDeviceManager_setPlaybackDeviceVolume" => {
            if let Some(v) = doc.get("volume").as_i64() {
                // Agora device volume is 0..=255; map to 0..=100% scale.
                st.playback_device_volume = ((v.clamp(0, 255) * 100) / 255) as i32;
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        "AudioDeviceManager_getPlaybackDeviceVolume" => {
            let v = ((st.playback_device_volume.clamp(0, 100) * 255) / 100).clamp(0, 255);
            let res = Json::obj(vec![
                ("result", Json::int(0)),
                ("volume", Json::int(i64::from(v))),
            ])
            .to_string();
            Some((0, res))
        }
        "AudioDeviceManager_setRecordingDeviceVolume" => {
            if let Some(v) = doc.get("volume").as_i64() {
                st.recording_device_volume = ((v.clamp(0, 255) * 100) / 255) as i32;
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        "AudioDeviceManager_getRecordingDeviceVolume" => {
            let v = ((st.recording_device_volume.clamp(0, 100) * 255) / 100).clamp(0, 255);
            let res = Json::obj(vec![
                ("result", Json::int(0)),
                ("volume", Json::int(i64::from(v))),
            ])
            .to_string();
            Some((0, res))
        }
        "AudioDeviceManager_setPlaybackDeviceMute" => {
            st.playback_muted = doc.get_bool("mute").unwrap_or(false);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "AudioDeviceManager_getPlaybackDeviceMute" => {
            let res = Json::obj(vec![
                ("result", Json::int(0)),
                ("mute", Json::Bool(st.playback_muted)),
            ])
            .to_string();
            Some((0, res))
        }
        "AudioDeviceManager_setRecordingDeviceMute" => {
            st.recording_muted = doc.get_bool("mute").unwrap_or(false);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "AudioDeviceManager_getRecordingDeviceMute" => {
            let res = Json::obj(vec![
                ("result", Json::int(0)),
                ("mute", Json::Bool(st.recording_muted)),
            ])
            .to_string();
            Some((0, res))
        }
        _ => None,
    }
}

fn handle_spatial(st: &mut AgoraState, api: &str, doc: &Json) -> Option<(i32, String)> {
    match api {
        "LocalSpatialAudioEngine_initialize" => {
            st.spatial.enabled = true;
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_setMaxAudioRecvCount" => {
            if let Some(v) = doc.get("maxCount").as_i64() {
                st.spatial.max_recv_count = v as i32;
            }
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_setAudioRecvRange" => {
            if let Some(v) = doc.get("range").as_f64() {
                st.spatial.recv_range = v as f32;
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_setDistanceUnit" => {
            if let Some(v) = doc.get("unit").as_f64() {
                st.spatial.distance_unit = v as f32;
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_updateSelfPosition"
        | "LocalSpatialAudioEngine_updateSelfPositionEx" => {
            if let Some(pos) = parse_vec3(doc.get("position")) {
                st.spatial.self_pose.pos = pos;
            }
            if let Some(right) = parse_vec3(doc.get("axisRight")) {
                st.spatial.self_pose.right = right;
            }
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_updateRemotePosition"
        | "LocalSpatialAudioEngine_updateRemotePositionEx" => {
            let uid = doc.get_u64("uid").unwrap_or(0) as u32;
            if let Some(pos) = parse_vec3(doc.get("posInfo").get("position")) {
                st.spatial.set_remote_pos(uid, pos);
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_removeRemotePosition"
        | "LocalSpatialAudioEngine_removeRemotePositionEx" => {
            let uid = doc.get_u64("uid").unwrap_or(0) as u32;
            st.spatial.remote_pos.remove(&uid);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_clearRemotePositions"
        | "LocalSpatialAudioEngine_clearRemotePositionsEx" => {
            st.spatial.remote_pos.clear();
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_muteLocalAudioStream" => {
            st.spatial.local_muted = doc.get_bool("mute").unwrap_or(false);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_muteAllRemoteAudioStreams" => {
            st.spatial.all_remote_muted = doc.get_bool("mute").unwrap_or(false);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_muteRemoteAudioStream" => {
            let uid = doc.get_u64("uid").unwrap_or(0) as u32;
            let mute = doc.get_bool("mute").unwrap_or(false);
            st.spatial.set_remote_muted(uid, mute);
            st.sync_all_rooms();
            Some((0, ok_json()))
        }
        "LocalSpatialAudioEngine_setRemoteAudioAttenuation" => {
            let uid = doc.get_u64("uid").unwrap_or(0) as u32;
            if let Some(a) = doc.get("attenuation").as_f64() {
                st.spatial.set_remote_attenuation(uid, a as f32);
                st.sync_all_rooms();
            }
            Some((0, ok_json()))
        }
        _ => None,
    }
}

fn target_channel_id(st: &AgoraState, doc: &Json) -> Option<String> {
    doc.get("connection")
        .get_str("channelId")
        .or_else(|| doc.get_str("channelId"))
        .map(String::from)
        .or_else(|| st.primary_channel.clone())
}

#[cfg(target_arch = "x86_64")]
fn default_device_info(output: bool) -> (String, String) {
    let snap = voice::snapshot();
    let list = &snap.side(output).list;
    if let Some(ep) = list.first() {
        (ep.id.clone(), ep.name.clone())
    } else {
        (
            if output {
                "peerparty-default-out".to_string()
            } else {
                "peerparty-default-in".to_string()
            },
            if output {
                "Default Output".to_string()
            } else {
                "Default Input".to_string()
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_join_and_channel_and_audio_caps_are_enforced() {
        let mut st = AgoraState::default();
        let mut evs = Vec::new();
        let mut ops = PendingVoiceOps::default();
        let join_doc = Json::parse(r#"{"channelId":"room-1","uid":10}"#).expect("valid json");
        let first = handle_channel_join_leave(
            &mut st,
            "RtcEngine_joinChannel",
            &join_doc,
            &mut evs,
            &mut ops,
        );
        assert_eq!(first.map(|(code, _)| code), Some(0));
        assert_eq!(ops.joins.len(), 1);
        let dup = handle_channel_join_leave(
            &mut st,
            "RtcEngine_joinChannel",
            &join_doc,
            &mut evs,
            &mut ops,
        );
        assert_eq!(dup.map(|(code, _)| code), Some(-17));
        assert_eq!(st.channels.len(), 1);
        assert_eq!(st.channels.get("room-1").map(|c| c.local_uid), Some(10));

        for i in 1..MAX_CHANNELS {
            let doc = Json::parse(&format!(r#"{{"channelId":"extra-{i}","uid":{}}}"#, i + 100))
                .expect("valid json");
            let res = handle_channel_join_leave(
                &mut st,
                "RtcEngine_joinChannel",
                &doc,
                &mut evs,
                &mut ops,
            );
            assert_eq!(res.map(|(code, _)| code), Some(0));
        }
        let over = Json::parse(r#"{"channelId":"overflow","uid":999}"#).expect("valid json");
        let res =
            handle_channel_join_leave(&mut st, "RtcEngine_joinChannel", &over, &mut evs, &mut ops);
        assert_eq!(res.map(|(code, _)| code), Some(-17));
        assert_eq!(st.channels.len(), MAX_CHANNELS);

        for uid in 0..(MAX_SPATIAL_REMOTES as u32 + 16) {
            let mute_doc = Json::parse(&format!(
                r#"{{"channelId":"room-1","uid":{uid},"mute":true}}"#
            ))
            .expect("valid json");
            let _ = handle_media_and_streams(
                &mut st,
                "RtcEngine_muteRemoteAudioStream",
                &mute_doc,
                &[],
                &[],
                &mut evs,
                &mut ops,
            );
            let vol_doc = Json::parse(&format!(
                r#"{{"channelId":"room-1","uid":{uid},"volume":50}}"#
            ))
            .expect("valid json");
            let _ = handle_media_and_streams(
                &mut st,
                "RtcEngine_adjustUserPlaybackSignalVolume",
                &vol_doc,
                &[],
                &[],
                &mut evs,
                &mut ops,
            );
        }
        let ch = st.channels.get("room-1").expect("channel exists");
        assert_eq!(ch.muted_uids.len(), MAX_SPATIAL_REMOTES);
        assert_eq!(ch.user_volumes.len(), MAX_SPATIAL_REMOTES);
    }
}
