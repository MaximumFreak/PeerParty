//! C ABI types, constants, and internal state structs for ODIN Voice 1.x.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use peerparty_core::PeerId;

pub type OdinReturnCode = u32;
pub type OdinRoomHandle = usize;
pub type OdinMediaStreamHandle = usize;
pub type OdinResamplerHandle = usize;

pub(super) const OK: OdinReturnCode = 0;
pub(super) const ERR_FLAG: OdinReturnCode = 1 << 29;
pub(super) const ERR_NOT_INITIALIZED: OdinReturnCode = ERR_FLAG | 1;
pub(super) const ERR_INVALID_HANDLE: OdinReturnCode = ERR_FLAG | 2;
pub(super) const ERR_INVALID_ARGUMENT: OdinReturnCode = ERR_FLAG | 3;
pub(super) const ERR_BUFFER_TOO_SMALL: OdinReturnCode = ERR_FLAG | 4;
pub(super) const ERR_ALREADY_ADDED: OdinReturnCode = ERR_FLAG | 5;
pub(super) const ERR_UNSUPPORTED: OdinReturnCode = ERR_FLAG | 6;

pub(super) const DEFAULT_RATE: u32 = 48_000;
pub(super) const DEFAULT_CHANNELS: u8 = 2;
pub(super) const MAX_TARGET_PEERS: usize = 1024;
pub(super) const MAX_MIX_STREAMS: usize = 1024;
pub(super) const MAX_ROOMS: usize = 64;
pub(super) const MAX_STREAMS: usize = 1024;
pub(super) const MAX_RESAMPLERS: usize = 128;
pub(super) const MAX_PEERS_PER_ROOM: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinMediaStreamType {
    Audio = 0,
    Video = 1,
    Invalid = 2,
}

impl crate::sys::ffi::FfiDefault for OdinMediaStreamType {
    fn ffi_default() -> Self {
        Self::Invalid
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinNoiseSuppressionLevel {
    None = 0,
    Low = 1,
    Moderate = 2,
    High = 3,
    VeryHigh = 4,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinRoomConnectionState {
    Connecting = 0,
    Connected = 1,
    Disconnecting = 2,
    Disconnected = 3,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinRoomConnectionStateChangeReason {
    ClientRequested = 0,
    ServerRequested = 1,
    ConnectionLost = 2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinTokenAudience {
    None = 0,
    Gateway = 1,
    Sfu = 2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinUserDataTarget {
    Peer = 0,
    Room = 1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OdinAudioStreamConfig {
    pub sample_rate: u32,
    pub channel_count: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinEventTag {
    Joined = 0,
    PeerJoined = 1,
    PeerLeft = 2,
    PeerUserDataChanged = 3,
    MediaAdded = 4,
    MediaRemoved = 5,
    MediaActiveStateChanged = 6,
    RoomUserDataChanged = 7,
    RoomConnectionStateChanged = 8,
    MessageReceived = 9,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventJoinedData {
    pub room_id: *const c_char,
    pub room_id_len: usize,
    pub room_user_data: *const u8,
    pub room_user_data_len: usize,
    pub customer: *const c_char,
    pub customer_len: usize,
    pub own_peer_id: u64,
    pub own_user_id: *const c_char,
    pub own_user_id_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventPeerJoinedData {
    pub peer_id: u64,
    pub peer_user_data: *const u8,
    pub peer_user_data_len: usize,
    pub user_id: *const c_char,
    pub user_id_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventPeerLeftData {
    pub peer_id: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventPeerUserDataChangedData {
    pub peer_id: u64,
    pub peer_user_data: *const u8,
    pub peer_user_data_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMediaAddedData {
    pub peer_id: u64,
    pub media_handle: OdinMediaStreamHandle,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMediaRemovedData {
    pub peer_id: u64,
    pub media_handle: OdinMediaStreamHandle,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMediaActiveStateChangedData {
    pub peer_id: u64,
    pub media_handle: OdinMediaStreamHandle,
    pub active: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventRoomUserDataChangedData {
    pub room_user_data: *const u8,
    pub room_user_data_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventRoomConnectionStateChangedData {
    pub state: OdinRoomConnectionState,
    pub reason: OdinRoomConnectionStateChangeReason,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMessageReceivedData {
    pub peer_id: u64,
    pub data: *const u8,
    pub data_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union OdinEventUnion {
    pub joined: OdinEventJoinedData,
    pub peer_joined: OdinEventPeerJoinedData,
    pub peer_left: OdinEventPeerLeftData,
    pub peer_user_data_changed: OdinEventPeerUserDataChangedData,
    pub media_added: OdinEventMediaAddedData,
    pub media_removed: OdinEventMediaRemovedData,
    pub media_active_state_changed: OdinEventMediaActiveStateChangedData,
    pub room_user_data_changed: OdinEventRoomUserDataChangedData,
    pub room_connection_state_changed: OdinEventRoomConnectionStateChangedData,
    pub message_received: OdinEventMessageReceivedData,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEvent {
    pub tag: OdinEventTag,
    pub data: OdinEventUnion,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OdinConnectionStats {
    pub udp_tx_datagrams: u64,
    pub udp_tx_acks: u64,
    pub udp_tx_bytes: u64,
    pub udp_rx_datagrams: u64,
    pub udp_rx_acks: u64,
    pub udp_rx_bytes: u64,
    pub cwnd: u64,
    pub congestion_events: u64,
    pub rtt: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinApmConfig {
    pub voice_activity_detection: bool,
    pub voice_activity_detection_attack_probability: f32,
    pub voice_activity_detection_release_probability: f32,
    pub volume_gate: bool,
    pub volume_gate_attack_loudness: f32,
    pub volume_gate_release_loudness: f32,
    pub echo_canceller: bool,
    pub high_pass_filter: bool,
    pub pre_amplifier: bool,
    pub noise_suppression_level: OdinNoiseSuppressionLevel,
    pub transient_suppressor: bool,
    pub gain_controller: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OdinAudioStreamStats {
    pub packets_total: u32,
    pub packets_processed: u32,
    pub packets_arrived_too_early: u32,
    pub packets_arrived_too_late: u32,
    pub packets_dropped: u32,
    pub packets_invalid: u32,
    pub packets_repeated: u32,
    pub packets_lost: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinTokenOptions {
    pub customer: *const c_char,
    pub audience: OdinTokenAudience,
    pub lifetime: u64,
}

#[repr(C)]
pub struct OdinTokenGenerator {
    pub(super) access_key: String,
}

pub(super) type EventCallback = unsafe extern "C" fn(OdinRoomHandle, *const OdinEvent, *mut c_void);

#[derive(Clone, Copy)]
pub(super) struct CallbackSlot {
    pub(super) func: EventCallback,
    pub(super) extra: usize,
}

pub(super) struct RemotePeer {
    pub(super) lan_peer: PeerId,
    pub(super) odin_id: u64,
    pub(super) user_data: Vec<u8>,
    pub(super) pos: Option<[f32; 2]>,
    pub(super) media_handle: Option<OdinMediaStreamHandle>,
    pub(super) active: bool,
}

pub(super) struct RoomState {
    pub(super) joined: bool,
    pub(super) room_id: String,
    pub(super) voice_room: String,
    pub(super) customer: String,
    pub(super) own_peer_id: u64,
    pub(super) own_user_id: String,
    pub(super) own_user_data: Vec<u8>,
    pub(super) room_user_data: Vec<u8>,
    pub(super) position_scale: f32,
    pub(super) own_pos: Option<[f32; 2]>,
    pub(super) callback: Option<CallbackSlot>,
    pub(super) peers: HashMap<PeerId, RemotePeer>,
    pub(super) stats: OdinConnectionStats,
}

pub(super) struct MediaStream {
    pub(super) media_id: u16,
    pub(super) peer_id: u64,
    pub(super) room_handle: Option<OdinRoomHandle>,
    pub(super) is_input: bool,
    pub(super) sample_rate: u32,
    pub(super) channel_count: u8,
    pub(super) ring: VecDeque<f32>,
    pub(super) stats: OdinAudioStreamStats,
    pub(super) active: bool,
}

pub(super) struct ResamplerState {
    pub(super) from_rate: u32,
    pub(super) to_rate: u32,
    pub(super) channels: usize,
}

pub(super) struct V1State {
    pub(super) ref_count: usize,
    pub(super) output_rate: u32,
    pub(super) output_channels: u8,
    pub(super) next_room: OdinRoomHandle,
    pub(super) next_stream: OdinMediaStreamHandle,
    pub(super) next_media_id: u16,
    pub(super) next_resampler: OdinResamplerHandle,
    pub(super) rooms: HashMap<OdinRoomHandle, RoomState>,
    pub(super) streams: HashMap<OdinMediaStreamHandle, MediaStream>,
    pub(super) resamplers: HashMap<OdinResamplerHandle, ResamplerState>,
    pub(super) pump_stop: Option<Arc<AtomicBool>>,
    pub(super) pump_thread: Option<std::thread::JoinHandle<()>>,
}

impl Default for V1State {
    fn default() -> Self {
        Self {
            ref_count: 0,
            output_rate: DEFAULT_RATE,
            output_channels: DEFAULT_CHANNELS,
            next_room: 1,
            next_stream: 1,
            next_media_id: 1,
            next_resampler: 1,
            rooms: HashMap::new(),
            streams: HashMap::new(),
            resamplers: HashMap::new(),
            pump_stop: None,
            pump_thread: None,
        }
    }
}

pub(super) enum OwnedEvent {
    Joined {
        room_id: CString,
        room_user_data: Vec<u8>,
        customer: CString,
        own_peer_id: u64,
        own_user_id: CString,
    },
    PeerJoined {
        peer_id: u64,
        peer_user_data: Vec<u8>,
        user_id: CString,
    },
    PeerLeft {
        peer_id: u64,
    },
    PeerUserDataChanged {
        peer_id: u64,
        peer_user_data: Vec<u8>,
    },
    MediaAdded {
        peer_id: u64,
        media_handle: OdinMediaStreamHandle,
    },
    MediaRemoved {
        peer_id: u64,
        media_handle: OdinMediaStreamHandle,
    },
    MediaActiveStateChanged {
        peer_id: u64,
        media_handle: OdinMediaStreamHandle,
        active: bool,
    },
    RoomUserDataChanged {
        room_user_data: Vec<u8>,
    },
    RoomConnectionStateChanged {
        state: OdinRoomConnectionState,
        reason: OdinRoomConnectionStateChangeReason,
    },
    MessageReceived {
        peer_id: u64,
        data: Vec<u8>,
    },
}
