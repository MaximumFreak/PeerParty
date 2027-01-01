//! Shared state, LAN wire framing, 3D spatial audio math, and background pump for the
//! Agora RTC Iris stand-in.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CString, c_char, c_void};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::PeerId;
use peerparty_core::sync::{Condvar, traced::Mutex};
use peerparty_hook_rt::util::json::Json;

use crate::net::Front;
use crate::voice::{self, RoomEvent};

pub const ROOM_PREFIX: &str = "agora:";
pub const MAX_STREAM_MSG_LEN: usize = 64 * 1024;
pub const MAX_RING_SAMPLES: usize = 48_000 * 2;
pub const MAX_DATA_STREAMS: i32 = 5;
pub const MAX_CHANNELS: usize = 32;

/// Iris event names with Terra-generated 7-hex signature hashes matching Agora RTC 4.x.
pub mod events {
    pub const ON_LOCAL_USER_REGISTERED: &str =
        "RtcEngineEventHandler_onLocalUserRegistered_1922dd1";
    pub const ON_USER_INFO_UPDATED: &str = "RtcEngineEventHandler_onUserInfoUpdated_2120245";
    pub const ON_JOIN_CHANNEL_SUCCESS: &str = "RtcEngineEventHandler_onJoinChannelSuccess_263e4cd";
    pub const ON_LEAVE_CHANNEL: &str = "RtcEngineEventHandler_onLeaveChannel_c8e730d";
    pub const ON_USER_JOINED: &str = "RtcEngineEventHandler_onUserJoined_c5499bd";
    pub const ON_USER_OFFLINE: &str = "RtcEngineEventHandler_onUserOffline_0a32aac";
    pub const ON_USER_MUTE_AUDIO: &str = "RtcEngineEventHandler_onUserMuteAudio_0aac2fe";
    pub const ON_CONNECTION_STATE_CHANGED: &str =
        "RtcEngineEventHandler_onConnectionStateChanged_4075a9c";
    pub const ON_AUDIO_VOLUME_INDICATION: &str =
        "RtcEngineEventHandler_onAudioVolumeIndication_781482a";
    pub const ON_STREAM_MESSAGE: &str = "RtcEngineEventHandler_onStreamMessage_99898cb";
    pub const ON_LOCAL_AUDIO_STATE_CHANGED: &str =
        "RtcEngineEventHandler_onLocalAudioStateChanged_13b6c02";
    pub const ON_REMOTE_AUDIO_STATE_CHANGED: &str =
        "RtcEngineEventHandler_onRemoteAudioStateChanged_056772e";
    pub const ON_CLIENT_ROLE_CHANGED: &str = "RtcEngineEventHandler_onClientRoleChanged_2acaf10";
}

/// Wire tags carried inside `voice::send_data` / `voice::send_data_to` for `agora:<channel>`.
pub mod wire {
    pub const HELLO: u8 = 0x01;
    pub const MUTE_AUDIO: u8 = 0x02;
    pub const STREAM_MSG: u8 = 0x03;
}

/// C callback parameter matching `IrisRtcCEventParam` in Agora's Iris C API.
#[repr(C)]
pub struct IrisRtcCEventParam {
    pub event: *const c_char,
    pub data: *const c_char,
    pub data_size: u32,
    pub result: *mut c_char,
    pub buffer: *mut *mut c_void,
    pub length: *mut u32,
    pub buffer_count: u32,
}

pub type IrisEventCallback = unsafe extern "C" fn(*const IrisRtcCEventParam);

/// Deterministic non-zero 32-bit Agora UID derived from a 16-byte `PeerId`.
pub fn peer_uid(peer: PeerId) -> u32 {
    crate::voice::fnv1a_u32(peer.0)
}

/// Deterministic non-zero 32-bit Agora UID derived from a string user account.
pub fn account_uid(account: &str) -> u32 {
    crate::voice::fnv1a_u32(account.bytes())
}

pub fn voice_room_name(channel_id: &str) -> String {
    format!("{ROOM_PREFIX}{channel_id}")
}

pub fn encode_hello(uid: u32, user_account: &str) -> Vec<u8> {
    let acc = user_account.as_bytes();
    let acc_len = acc.len().min(255);
    let mut out = Vec::with_capacity(1 + 4 + 1 + acc_len);
    out.push(wire::HELLO);
    out.extend_from_slice(&uid.to_le_bytes());
    out.push(acc_len as u8);
    out.extend_from_slice(acc.get(..acc_len).unwrap_or(acc));
    out
}

pub fn decode_hello(payload: &[u8]) -> Option<(u32, String)> {
    let (&tag, rest) = payload.split_first()?;
    if tag != wire::HELLO {
        return None;
    }
    let (&[b0, b1, b2, b3, acc_len_u8], tail) = rest.split_first_chunk::<5>()?;
    let uid = u32::from_le_bytes([b0, b1, b2, b3]);
    let acc_len = usize::from(acc_len_u8);
    let acc_bytes = tail.get(..acc_len)?;
    let acc = String::from_utf8_lossy(acc_bytes).into_owned();
    Some((uid, acc))
}

pub fn encode_mute_audio(uid: u32, muted: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(6);
    out.push(wire::MUTE_AUDIO);
    out.extend_from_slice(&uid.to_le_bytes());
    out.push(u8::from(muted));
    out
}

pub fn decode_mute_audio(payload: &[u8]) -> Option<(u32, bool)> {
    let (&tag, rest) = payload.split_first()?;
    if tag != wire::MUTE_AUDIO {
        return None;
    }
    let (&[b0, b1, b2, b3, muted], _) = rest.split_first_chunk::<5>()?;
    let uid = u32::from_le_bytes([b0, b1, b2, b3]);
    Some((uid, muted != 0))
}

pub fn encode_stream_msg(stream_id: i32, sent_ts: u64, data: &[u8]) -> Vec<u8> {
    let capped = data
        .get(..data.len().min(MAX_STREAM_MSG_LEN))
        .unwrap_or(data);
    let mut out = Vec::with_capacity(1 + 4 + 8 + capped.len());
    out.push(wire::STREAM_MSG);
    out.extend_from_slice(&stream_id.to_le_bytes());
    out.extend_from_slice(&sent_ts.to_le_bytes());
    out.extend_from_slice(capped);
    out
}

pub fn decode_stream_msg(payload: &[u8]) -> Option<(i32, u64, &[u8])> {
    let (&tag, rest) = payload.split_first()?;
    if tag != wire::STREAM_MSG {
        return None;
    }
    let (&[s0, s1, s2, s3, t0, t1, t2, t3, t4, t5, t6, t7], body) =
        rest.split_first_chunk::<12>()?;
    let stream_id = i32::from_le_bytes([s0, s1, s2, s3]);
    let sent_ts = u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]);
    Some((stream_id, sent_ts, body))
}

#[derive(Clone, Copy, Debug)]
pub struct SelfPose {
    pub pos: [f32; 3],
    pub right: [f32; 3],
}

impl Default for SelfPose {
    fn default() -> Self {
        Self {
            pos: [0.0, 0.0, 0.0],
            right: [1.0, 0.0, 0.0],
        }
    }
}

#[derive(Clone, Debug)]
pub struct SpatialState {
    pub enabled: bool,
    pub recv_range: f32,
    pub distance_unit: f32,
    pub max_recv_count: i32,
    pub self_pose: SelfPose,
    pub remote_pos: HashMap<u32, [f32; 3]>,
    pub remote_attenuation: HashMap<u32, f32>,
    pub local_muted: bool,
    pub all_remote_muted: bool,
    pub muted_remotes: HashSet<u32>,
}

impl Default for SpatialState {
    fn default() -> Self {
        Self {
            enabled: false,
            recv_range: 50.0,
            distance_unit: 1.0,
            max_recv_count: 16,
            self_pose: SelfPose::default(),
            remote_pos: HashMap::new(),
            remote_attenuation: HashMap::new(),
            local_muted: false,
            all_remote_muted: false,
            muted_remotes: HashSet::new(),
        }
    }
}

pub const MAX_SPATIAL_REMOTES: usize = 256;

impl SpatialState {
    pub fn set_remote_pos(&mut self, uid: u32, pos: [f32; 3]) {
        if self.remote_pos.len() >= MAX_SPATIAL_REMOTES && !self.remote_pos.contains_key(&uid) {
            return;
        }
        self.remote_pos.insert(uid, pos);
    }

    pub fn set_remote_attenuation(&mut self, uid: u32, attenuation: f32) {
        if self.remote_attenuation.len() >= MAX_SPATIAL_REMOTES
            && !self.remote_attenuation.contains_key(&uid)
        {
            return;
        }
        self.remote_attenuation.insert(uid, attenuation);
    }

    pub fn set_remote_muted(&mut self, uid: u32, muted: bool) {
        if muted {
            if self.muted_remotes.len() < MAX_SPATIAL_REMOTES || self.muted_remotes.contains(&uid) {
                self.muted_remotes.insert(uid);
            }
        } else {
            self.muted_remotes.remove(&uid);
        }
    }

    /// Computes `(volume_gain, stereo_pan)` for a remote speaker from 3D positions.
    /// `volume_gain` is in `0.0..=1.0`, `stereo_pan` is in `-1.0..=1.0`.
    pub fn compute_gain_pan(&self, remote: [f32; 3], attenuation: f32) -> (f32, f32) {
        let unit = if self.distance_unit.is_finite() && self.distance_unit > 0.0 {
            self.distance_unit
        } else {
            1.0
        };
        let dx = (remote[0] - self.self_pose.pos[0]) * unit;
        let dy = (remote[1] - self.self_pose.pos[1]) * unit;
        let dz = (remote[2] - self.self_pose.pos[2]) * unit;
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        if !dist.is_finite() {
            return (1.0, 0.0);
        }
        let range = if self.recv_range.is_finite() && self.recv_range > 0.0 {
            self.recv_range
        } else {
            50.0
        };
        if dist >= range {
            return (0.0, 0.0);
        }
        let atten = attenuation.clamp(0.0, 1.0);
        let linear = (1.0 - dist / range).clamp(0.0, 1.0);
        let gain = 1.0 - atten * (1.0 - linear);
        let pan = if dist > 1e-4 {
            let dot = dx * self.self_pose.right[0]
                + dy * self.self_pose.right[1]
                + dz * self.self_pose.right[2];
            (dot / dist).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        (gain.clamp(0.0, 1.0), pan)
    }
}

#[derive(Clone, Debug)]
pub struct ChannelState {
    pub channel_id: String,
    pub room_name: String,
    pub local_uid: u32,
    pub user_account: String,
    pub client_role: i32,
    pub local_audio_muted: bool,
    pub all_remote_muted: bool,
    pub muted_uids: HashSet<u32>,
    pub user_volumes: HashMap<u32, f32>,
    pub peers: HashMap<PeerId, u32>,
    pub uid_to_peer: HashMap<u32, PeerId>,
    pub peer_accounts: HashMap<u32, String>,
    pub joined_at: Instant,
    pub next_stream_id: i32,
}

impl ChannelState {
    pub fn new(channel_id: String, local_uid: u32, user_account: String, client_role: i32) -> Self {
        let room_name = voice_room_name(&channel_id);
        Self {
            channel_id,
            room_name,
            local_uid,
            user_account,
            client_role,
            local_audio_muted: false,
            all_remote_muted: false,
            muted_uids: HashSet::new(),
            user_volumes: HashMap::new(),
            peers: HashMap::new(),
            uid_to_peer: HashMap::new(),
            peer_accounts: HashMap::new(),
            joined_at: Instant::now(),
            next_stream_id: 1,
        }
    }

    pub fn connection_json(&self) -> Json {
        Json::obj(vec![
            ("channelId", Json::str(&self.channel_id)),
            ("localUid", Json::u64(u64::from(self.local_uid))),
        ])
    }
}

/// Pending voice-layer actions collected under `STATE` and executed after unlock.
#[derive(Clone, Debug, Default)]
pub struct PendingVoiceOps {
    pub joins: Vec<(String, Vec<u8>)>,
    pub leaves: Vec<String>,
    pub sends: Vec<(String, Vec<u8>)>,
    pub device_choices: Vec<(bool, voice::Choice)>,
    pub stop_pump: bool,
}

impl PendingVoiceOps {
    /// Executes queued voice joins, leaves, data sends, device changes, and pump shutdown.
    /// Must be called after dropping the `STATE` mutex guard.
    #[cfg(target_arch = "x86_64")]
    pub fn flush(self) {
        if let Some(lan) = crate::net::lan() {
            for (room, hello) in self.joins {
                voice::join(lan, &room, true, true);
                voice::send_data(lan, &room, &hello);
            }
            for room in self.leaves {
                voice::leave(lan, &room);
            }
            for (room, pkt) in self.sends {
                voice::send_data(lan, &room, &pkt);
            }
        }
        for (output, choice) in self.device_choices {
            voice::choose_device(output, choice);
        }
        if self.stop_pump {
            stop_pump();
        }
    }
}

/// Pending event queued for delivery outside the state lock.
#[derive(Clone, Debug)]
pub struct PendingEvent {
    pub name: &'static str,
    pub data: String,
    /// Optional binary payload pinned during the synchronous `onEvent` callback.
    pub pinned_bytes: Option<Vec<u8>>,
}

pub struct AgoraState {
    pub initialized: bool,
    pub app_id: String,
    pub channel_profile: i32,
    pub client_role: i32,
    pub audio_enabled: bool,
    pub local_audio_enabled: bool,
    pub recording_volume: i32,
    pub playback_volume: i32,
    pub recording_device_volume: i32,
    pub playback_device_volume: i32,
    pub recording_muted: bool,
    pub playback_muted: bool,
    pub local_user_account: String,
    pub local_uid: u32,
    pub primary_channel: Option<String>,
    pub channels: HashMap<String, ChannelState>,
    pub spatial: SpatialState,
    pub volume_indication_ms: i32,
    pub last_volume_indication: Instant,
    #[cfg(target_arch = "x86_64")]
    pub active_engines: HashSet<usize>,
    pub event_handler_handles: HashMap<usize, IrisEventCallback>,
    pub active_event_handlers: HashSet<usize>,
    pub in_flight_dispatches: usize,
    pub pull_ring: VecDeque<i16>,
    #[cfg(target_arch = "x86_64")]
    pub pull_scratch: Vec<i16>,
    pub start_time: Instant,
}

impl Default for AgoraState {
    fn default() -> Self {
        Self {
            initialized: false,
            app_id: String::new(),
            channel_profile: 0,
            client_role: 1, // BROADCASTER
            audio_enabled: true,
            local_audio_enabled: true,
            recording_volume: 100,
            playback_volume: 100,
            recording_device_volume: 100,
            playback_device_volume: 100,
            recording_muted: false,
            playback_muted: false,
            local_user_account: String::new(),
            local_uid: 0,
            primary_channel: None,
            channels: HashMap::new(),
            spatial: SpatialState::default(),
            volume_indication_ms: 0,
            last_volume_indication: Instant::now(),
            #[cfg(target_arch = "x86_64")]
            active_engines: HashSet::new(),
            event_handler_handles: HashMap::new(),
            active_event_handlers: HashSet::new(),
            in_flight_dispatches: 0,
            pull_ring: VecDeque::new(),
            #[cfg(target_arch = "x86_64")]
            pull_scratch: Vec::new(),
            start_time: Instant::now(),
        }
    }
}

impl AgoraState {
    pub fn active_callbacks(&self) -> Vec<IrisEventCallback> {
        let mut out: Vec<IrisEventCallback> = Vec::new();
        for handle in &self.active_event_handlers {
            if let Some(&cb) = self.event_handler_handles.get(handle)
                && !out.iter().any(|&c| std::ptr::fn_addr_eq(c, cb))
            {
                out.push(cb);
            }
        }
        out
    }

    pub fn reset(&mut self) -> Vec<String> {
        let rooms: Vec<String> = self
            .channels
            .values()
            .map(|c| c.room_name.clone())
            .collect();
        self.channels.clear();
        self.primary_channel = None;
        self.initialized = false;
        self.spatial = SpatialState::default();
        self.pull_ring.clear();
        #[cfg(target_arch = "x86_64")]
        self.pull_scratch.clear();
        self.active_event_handlers.clear();
        rooms
    }

    pub fn effective_local_sending(&self, ch: &ChannelState) -> bool {
        self.audio_enabled
            && self.local_audio_enabled
            && !self.recording_muted
            && !ch.local_audio_muted
            && !self.spatial.local_muted
            && ch.client_role != 2 // 2 = AUDIENCE
    }

    pub fn effective_remote_receiving(&self, ch: &ChannelState) -> bool {
        self.audio_enabled
            && !self.playback_muted
            && !ch.all_remote_muted
            && !self.spatial.all_remote_muted
    }

    fn sync_channel(&self, ch: &ChannelState) {
        let sending = self.effective_local_sending(ch);
        let receiving = self.effective_remote_receiving(ch);
        voice::set_sending(&ch.room_name, sending);
        voice::set_receiving(&ch.room_name, None, receiving);
        voice::set_sending_volume(
            &ch.room_name,
            (self.recording_volume as f32 * (self.recording_device_volume as f32 / 100.0) * 0.5)
                .clamp(0.0, 100.0),
        );
        let base_out =
            (self.playback_volume as f32 * (self.playback_device_volume as f32 / 100.0) * 0.5)
                .clamp(0.0, 100.0);
        voice::set_volume(&ch.room_name, None, base_out);

        for (&peer, &uid) in &ch.peers {
            let muted = ch.muted_uids.contains(&uid) || self.spatial.muted_remotes.contains(&uid);
            voice::set_receiving(&ch.room_name, Some(peer), !muted);
            let user_vol = ch.user_volumes.get(&uid).copied().unwrap_or(1.0);
            if self.spatial.enabled
                && let Some(&rpos) = self.spatial.remote_pos.get(&uid)
            {
                let atten = self
                    .spatial
                    .remote_attenuation
                    .get(&uid)
                    .copied()
                    .unwrap_or(0.5);
                let (gain, pan) = self.spatial.compute_gain_pan(rpos, atten);
                voice::set_volume(
                    &ch.room_name,
                    Some(peer),
                    (user_vol * gain * 50.0).clamp(0.0, 100.0),
                );
                voice::set_pan(&ch.room_name, peer, pan);
            } else {
                voice::set_volume(
                    &ch.room_name,
                    Some(peer),
                    (user_vol * 50.0).clamp(0.0, 100.0),
                );
                voice::set_pan(&ch.room_name, peer, 0.0);
            }
        }
    }

    pub fn sync_room_audio(&self, channel_id: &str) {
        let Some(ch) = self.channels.get(channel_id) else {
            return;
        };
        self.sync_channel(ch);
    }

    pub fn sync_all_rooms(&self) {
        for ch in self.channels.values() {
            self.sync_channel(ch);
        }
    }
}

pub static STATE: LazyLock<Mutex<AgoraState>> =
    LazyLock::new(|| Mutex::new("voice.agora.state", AgoraState::default()));

/// Condition variable notified when `AgoraState::in_flight_dispatches` reaches zero.
pub(super) static DISPATCH_CV: LazyLock<Condvar> = LazyLock::new(Condvar::new);

thread_local! {
    static IN_CALLBACK_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Returns `true` when the calling thread is currently executing an Iris event callback.
#[cfg(target_arch = "x86_64")]
pub(super) fn in_callback() -> bool {
    IN_CALLBACK_DEPTH.with(Cell::get) > 0
}

/// RAII token keeping `AgoraState::in_flight_dispatches` incremented across unlocked
/// callback delivery so `DestroyIrisEventHandler` waits for in-flight dispatches to drain.
pub(super) struct DispatchGuard;

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        let mut st = crate::sys::lock(&STATE);
        st.in_flight_dispatches = st.in_flight_dispatches.saturating_sub(1);
        if st.in_flight_dispatches == 0 {
            DISPATCH_CV.notify_all();
        }
    }
}

/// Increments `in_flight_dispatches` while `STATE` is still held if there are both
/// callbacks and pending events to deliver.
pub(super) fn begin_dispatch(
    st: &mut AgoraState,
    callbacks: &[IrisEventCallback],
    pending: &[PendingEvent],
) -> Option<DispatchGuard> {
    if callbacks.is_empty() || pending.is_empty() {
        return None;
    }
    st.in_flight_dispatches = st.in_flight_dispatches.saturating_add(1);
    Some(DispatchGuard)
}

static PUMP_RUNNING: AtomicBool = AtomicBool::new(false);
static PUMP_GEN: AtomicU64 = AtomicU64::new(0);

pub fn ensure_pump_started() {
    if PUMP_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let generation = PUMP_GEN.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if let Err(err) = std::thread::Builder::new()
            .name("peerparty-agora".into())
            .spawn(move || pump_loop(generation))
        {
            PUMP_RUNNING.store(false, Ordering::Release);
            crate::log!("agora: failed to spawn peerparty-agora thread: {err}");
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub fn stop_pump() {
    PUMP_GEN.fetch_add(1, Ordering::AcqRel);
    PUMP_RUNNING.store(false, Ordering::Release);
}

fn pump_loop(generation: u64) {
    crate::net::subscribe(Front::Agora);
    while PUMP_RUNNING.load(Ordering::Acquire) && PUMP_GEN.load(Ordering::Acquire) == generation {
        let (callbacks, events, dispatch_guard) = pump_once();
        for ev in events {
            dispatch_event(&callbacks, ev);
        }
        drop(dispatch_guard);
        crate::net::wait_events(Front::Agora, Duration::from_millis(20));
    }
}

/// Executes one poll iteration against PeerParty's LAN voice rooms.
pub(super) fn pump_once() -> (
    Vec<IrisEventCallback>,
    Vec<PendingEvent>,
    Option<DispatchGuard>,
) {
    let lan = crate::net::lan();
    if let Some(lan) = lan {
        for ev in crate::net::take(Front::Agora) {
            voice::on_event(lan, &ev);
        }
        voice::pump(lan);
    }
    let mut pending = Vec::new();
    let mut pending_hellos: Vec<(String, PeerId, Vec<u8>)> = Vec::new();

    let mut guard = crate::sys::lock(&STATE);
    let callbacks = guard.active_callbacks();
    if !guard.initialized || guard.channels.is_empty() {
        return (callbacks, pending, None);
    }

    let mut rooms_to_sync = Vec::new();
    let st = &mut *guard;

    for (cid, ch) in &mut st.channels {
        let evs = voice::take(&ch.room_name);

        for ev in evs {
            match ev {
                RoomEvent::Joined(peer) => {
                    let uid = peer_uid(peer);
                    let hello = encode_hello(ch.local_uid, &ch.user_account);
                    if lan.is_some() {
                        pending_hellos.push((ch.room_name.clone(), peer, hello));
                    }
                    ch.peers.insert(peer, uid);
                    ch.uid_to_peer.insert(uid, peer);
                    let conn = ch.connection_json();
                    pending.push(PendingEvent {
                        name: events::ON_USER_JOINED,
                        data: Json::obj(vec![
                            ("connection", conn.clone()),
                            ("remoteUid", Json::u64(u64::from(uid))),
                            ("elapsed", Json::int(1)),
                        ])
                        .to_string(),
                        pinned_bytes: None,
                    });
                    pending.push(PendingEvent {
                        name: events::ON_REMOTE_AUDIO_STATE_CHANGED,
                        data: Json::obj(vec![
                            ("connection", conn),
                            ("remoteUid", Json::u64(u64::from(uid))),
                            ("state", Json::int(2)),  // DECODING
                            ("reason", Json::int(6)), // REMOTE_UNMUTED
                            ("elapsed", Json::int(1)),
                        ])
                        .to_string(),
                        pinned_bytes: None,
                    });
                    if !rooms_to_sync.contains(cid) {
                        rooms_to_sync.push(cid.clone());
                    }
                }
                RoomEvent::Left(peer) => {
                    if let Some(uid) = ch.peers.remove(&peer) {
                        ch.uid_to_peer.remove(&uid);
                        ch.peer_accounts.remove(&uid);
                        let conn = ch.connection_json();
                        pending.push(PendingEvent {
                            name: events::ON_REMOTE_AUDIO_STATE_CHANGED,
                            data: Json::obj(vec![
                                ("connection", conn.clone()),
                                ("remoteUid", Json::u64(u64::from(uid))),
                                ("state", Json::int(0)),  // STOPPED
                                ("reason", Json::int(7)), // REMOTE_OFFLINE
                                ("elapsed", Json::int(1)),
                            ])
                            .to_string(),
                            pinned_bytes: None,
                        });
                        pending.push(PendingEvent {
                            name: events::ON_USER_OFFLINE,
                            data: Json::obj(vec![
                                ("connection", conn),
                                ("remoteUid", Json::u64(u64::from(uid))),
                                ("reason", Json::int(0)), // USER_OFFLINE_QUIT
                            ])
                            .to_string(),
                            pinned_bytes: None,
                        });
                    }
                }
                RoomEvent::Data(peer, bytes) => {
                    if handle_room_data(ch, peer, &bytes, &mut pending)
                        && !rooms_to_sync.contains(cid)
                    {
                        rooms_to_sync.push(cid.clone());
                    }
                }
                RoomEvent::Audio(_peer, frame) => {
                    let excess = st
                        .pull_ring
                        .len()
                        .saturating_add(frame.samples.len())
                        .saturating_sub(MAX_RING_SAMPLES);
                    if excess > 0 {
                        let drain_n = excess.min(st.pull_ring.len());
                        st.pull_ring.drain(..drain_n);
                    }
                    st.pull_ring.extend(frame.samples);
                }
                RoomEvent::Speaking(_, _) => {}
            }
        }
    }

    for cid in rooms_to_sync {
        st.sync_room_audio(&cid);
    }

    // Periodic audio volume indication if enabled.
    if st.volume_indication_ms > 0
        && st.last_volume_indication.elapsed()
            >= Duration::from_millis(st.volume_indication_ms as u64)
    {
        st.last_volume_indication = Instant::now();
        for ch in st.channels.values() {
            let mut speakers = Vec::new();
            let mut total = 0i64;
            if voice::talking(&ch.room_name) && st.effective_local_sending(ch) {
                speakers.push(Json::obj(vec![
                    ("uid", Json::u64(0)),
                    ("volume", Json::int(120)),
                    ("vad", Json::int(1)),
                    ("voicePitch", Json::Num(0.0)),
                ]));
                total = 120;
            }
            let count = speakers.len() as u64;
            pending.push(PendingEvent {
                name: events::ON_AUDIO_VOLUME_INDICATION,
                data: Json::obj(vec![
                    ("connection", ch.connection_json()),
                    ("speakers", Json::Arr(speakers)),
                    ("speakerNumber", Json::u64(count)),
                    ("totalVolume", Json::int(total)),
                ])
                .to_string(),
                pinned_bytes: None,
            });
        }
    }

    let dispatch_guard = begin_dispatch(st, &callbacks, &pending);
    drop(guard);
    if let Some(lan) = lan {
        for (room, peer, hello) in pending_hellos {
            voice::send_data_to(lan, &room, &[peer], &hello);
        }
    }

    (callbacks, pending, dispatch_guard)
}

fn handle_room_data(
    ch: &mut ChannelState,
    peer: PeerId,
    bytes: &[u8],
    pending: &mut Vec<PendingEvent>,
) -> bool {
    if let Some((announced_uid, account)) = decode_hello(bytes) {
        let uid = if announced_uid != 0 {
            if ch
                .uid_to_peer
                .get(&announced_uid)
                .is_some_and(|&owner| owner != peer)
            {
                return false;
            }
            announced_uid
        } else {
            ch.peers
                .get(&peer)
                .copied()
                .unwrap_or_else(|| peer_uid(peer))
        };
        if ch.uid_to_peer.get(&uid).is_some_and(|&owner| owner != peer) {
            return false;
        }
        if let Some(old_uid) = ch.peers.insert(peer, uid)
            && old_uid != uid
        {
            ch.uid_to_peer.remove(&old_uid);
            ch.peer_accounts.remove(&old_uid);
            let conn = ch.connection_json();
            pending.push(PendingEvent {
                name: events::ON_REMOTE_AUDIO_STATE_CHANGED,
                data: Json::obj(vec![
                    ("connection", conn.clone()),
                    ("remoteUid", Json::u64(u64::from(old_uid))),
                    ("state", Json::int(0)),  // STOPPED
                    ("reason", Json::int(7)), // REMOTE_OFFLINE
                    ("elapsed", Json::int(1)),
                ])
                .to_string(),
                pinned_bytes: None,
            });
            pending.push(PendingEvent {
                name: events::ON_USER_OFFLINE,
                data: Json::obj(vec![
                    ("connection", conn.clone()),
                    ("remoteUid", Json::u64(u64::from(old_uid))),
                    ("reason", Json::int(0)), // USER_OFFLINE_QUIT
                ])
                .to_string(),
                pinned_bytes: None,
            });
            pending.push(PendingEvent {
                name: events::ON_USER_JOINED,
                data: Json::obj(vec![
                    ("connection", conn.clone()),
                    ("remoteUid", Json::u64(u64::from(uid))),
                    ("elapsed", Json::int(1)),
                ])
                .to_string(),
                pinned_bytes: None,
            });
            pending.push(PendingEvent {
                name: events::ON_REMOTE_AUDIO_STATE_CHANGED,
                data: Json::obj(vec![
                    ("connection", conn),
                    ("remoteUid", Json::u64(u64::from(uid))),
                    ("state", Json::int(2)),  // DECODING
                    ("reason", Json::int(6)), // REMOTE_UNMUTED
                    ("elapsed", Json::int(1)),
                ])
                .to_string(),
                pinned_bytes: None,
            });
        }
        ch.uid_to_peer.insert(uid, peer);
        if !account.is_empty() {
            ch.peer_accounts.insert(uid, account.clone());
            pending.push(PendingEvent {
                name: events::ON_USER_INFO_UPDATED,
                data: Json::obj(vec![
                    ("uid", Json::u64(u64::from(uid))),
                    (
                        "info",
                        Json::obj(vec![
                            ("uid", Json::u64(u64::from(uid))),
                            ("userAccount", Json::str(&account)),
                        ]),
                    ),
                ])
                .to_string(),
                pinned_bytes: None,
            });
        }
        return true;
    }

    if let Some((_uid, muted)) = decode_mute_audio(bytes) {
        if let Some(&uid) = ch.peers.get(&peer) {
            pending.push(PendingEvent {
                name: events::ON_USER_MUTE_AUDIO,
                data: Json::obj(vec![
                    ("connection", ch.connection_json()),
                    ("remoteUid", Json::u64(u64::from(uid))),
                    ("muted", Json::Bool(muted)),
                ])
                .to_string(),
                pinned_bytes: None,
            });
        }
    } else if let Some((stream_id, sent_ts, msg_data)) = decode_stream_msg(bytes)
        && let Some(&uid) = ch.peers.get(&peer)
    {
        let owned = msg_data.to_vec();
        let conn = ch.connection_json();
        let len = owned.len();
        // Placeholder; `dispatch_event` injects the pinned pointer address.
        pending.push(PendingEvent {
            name: events::ON_STREAM_MESSAGE,
            data: Json::obj(vec![
                ("connection", conn),
                ("remoteUid", Json::u64(u64::from(uid))),
                ("streamId", Json::int(i64::from(stream_id))),
                ("length", Json::u64(len as u64)),
                ("sentTs", Json::u64(sent_ts)),
            ])
            .to_string(),
            pinned_bytes: Some(owned),
        });
    }
    false
}

/// Synchronously invokes all registered Iris event callbacks for a single event.
pub fn dispatch_event(callbacks: &[IrisEventCallback], ev: PendingEvent) {
    if callbacks.is_empty() {
        return;
    }
    let Ok(c_name) = CString::new(ev.name) else {
        return;
    };

    // If the event carries binary data (e.g. `onStreamMessage`), pin it on the stack for
    // the duration of the callback and inject its address into the JSON `data` field.
    let mut pinned = ev.pinned_bytes;
    let final_json = if let Some(ref mut buf) = pinned {
        let ptr_val = buf.as_mut_ptr() as u64;
        if ev.data.len() > 2 && ev.data.ends_with('}') {
            let mut s = String::with_capacity(ev.data.len() + 32);
            s.push_str(&ev.data[..ev.data.len() - 1]);
            let _ = std::fmt::Write::write_fmt(&mut s, format_args!(",\"data\":{ptr_val}}}"));
            s
        } else if let Some(mut obj) = Json::parse(&ev.data)
            && let Json::Obj(ref mut pairs) = obj
        {
            pairs.push(("data".to_string(), Json::u64(ptr_val)));
            obj.to_string()
        } else {
            ev.data
        }
    } else {
        ev.data
    };

    let Ok(c_data) = CString::new(final_json.as_str()) else {
        return;
    };
    let mut result_buf = [0i8; 256];
    let param = IrisRtcCEventParam {
        event: c_name.as_ptr(),
        data: c_data.as_ptr(),
        data_size: final_json.len() as u32,
        result: result_buf.as_mut_ptr(),
        buffer: std::ptr::null_mut(),
        length: std::ptr::null_mut(),
        buffer_count: 0,
    };

    struct DepthGuard;
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            IN_CALLBACK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    IN_CALLBACK_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    let _depth = DepthGuard;

    for &cb in callbacks {
        // SAFETY: `cb` was registered by the game via `CreateIrisEventHandler` +
        // `RtcEngine_registerEventHandler`, and `param` (plus `c_name`, `c_data`,
        // `result_buf`, and `pinned`) stay valid for the full synchronous call.
        unsafe { cb(&param) };
    }
}
