//! JSON API dispatcher for Agora's `CallIrisApi` entry point.

use std::ffi::c_void;

use peerparty_hook_rt::util::json::Json;

use crate::{log, log_throttled};

use super::state::{
    AgoraState, ChannelState, MAX_CHANNELS, PendingEvent, PendingVoiceOps, account_uid,
    encode_hello, ensure_pump_started, events, peer_uid,
};

#[path = "api_device.rs"]
mod api_device;
#[path = "api_media.rs"]
mod api_media;

#[cfg(target_arch = "x86_64")]
use api_device::{default_device_json, device_list_json};
use api_device::{handle_audio_device, handle_spatial, int_result, ok_json};
use api_media::handle_media_and_streams;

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
            let acc = doc.get_str("userAccount").unwrap_or_default();
            let uid = account_uid(acc);
            st.local_user_account = acc.to_string();
            st.local_uid = uid;
            out_events.push(PendingEvent {
                name: events::ON_LOCAL_USER_REGISTERED,
                data: Json::obj(vec![
                    ("uid", Json::u64(u64::from(uid))),
                    ("userAccount", Json::str(acc)),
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
                .unwrap_or("default");
            if st.channels.contains_key(channel_id) || st.channels.len() >= MAX_CHANNELS {
                return Some((-17, int_result(-17)));
            }
            let channel_id = channel_id.to_string();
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

#[cfg(test)]
mod tests {
    use super::super::state::MAX_SPATIAL_REMOTES;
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
