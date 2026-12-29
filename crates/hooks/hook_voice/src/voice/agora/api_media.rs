//! Media control, volume, role, and data-stream handlers for Agora's `CallIrisApi`.

use std::ffi::c_void;

use peerparty_hook_rt::util::json::Json;

use super::super::state::{
    AgoraState, MAX_DATA_STREAMS, MAX_SPATIAL_REMOTES, MAX_STREAM_MSG_LEN, PendingEvent,
    PendingVoiceOps, encode_mute_audio, encode_stream_msg, events,
};
use super::api_device::{ok_json, target_channel_id};

pub(super) fn handle_media_and_streams(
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
                && len <= MAX_STREAM_MSG_LEN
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
