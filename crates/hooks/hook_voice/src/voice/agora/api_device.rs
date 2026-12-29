//! Audio device, spatial audio, and JSON response helpers for Agora's `CallIrisApi`.

use peerparty_hook_rt::util::json::Json;

#[cfg(target_arch = "x86_64")]
use crate::voice;
use crate::voice::Choice;

use super::super::state::{AgoraState, PendingVoiceOps};

pub(super) fn ok_json() -> String {
    r#"{"result":0}"#.to_string()
}

pub(super) fn int_result(code: i32) -> String {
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

pub(super) fn target_channel_id(st: &AgoraState, doc: &Json) -> Option<String> {
    doc.get("connection")
        .get_str("channelId")
        .or_else(|| doc.get_str("channelId"))
        .map(String::from)
        .or_else(|| st.primary_channel.clone())
}

#[cfg(target_arch = "x86_64")]
pub(super) fn device_list_json(is_output: bool, type_name: &str) -> (i32, String) {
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
pub(super) fn default_device_json(is_output: bool, type_name: &str) -> (i32, String) {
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

pub(super) fn handle_audio_device(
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

pub(super) fn handle_spatial(st: &mut AgoraState, api: &str, doc: &Json) -> Option<(i32, String)> {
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
