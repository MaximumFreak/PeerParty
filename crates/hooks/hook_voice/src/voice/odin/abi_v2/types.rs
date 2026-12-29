//! C ABI types, constants, error helpers, internal state, and datagram framing for ODIN Voice 2.x.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use peerparty_core::PeerId;

pub(super) const DATAGRAM_MAGIC: &[u8; 4] = b"ODN2";
pub(super) const OPUS_RATE: u32 = 48_000;
pub(super) const OPUS_FRAME_SAMPLES: usize = 960; // 20 ms @ 48 kHz
pub(super) const MAX_ROOMS: usize = 64;
pub(super) const MAX_PEERS_PER_ROOM: usize = 256;
pub(super) const MAX_CODECS: usize = 1024;
pub(super) const MAX_OUTBOUND_SOCKETS: usize = 256;

#[inline]
pub(super) fn readable_ptr<T>(ptr: *const T) -> bool {
    !ptr.is_null() && crate::sys::read::readable(ptr as usize, std::mem::size_of::<T>())
}

#[inline]
pub(super) fn writable_ptr<T>(ptr: *mut T) -> bool {
    !ptr.is_null() && crate::sys::win::writable(ptr as usize, std::mem::size_of::<T>())
}

#[inline]
pub(super) fn writable_slice<T>(ptr: *mut T, len: usize) -> bool {
    len == 0
        || (!ptr.is_null()
            && len
                .checked_mul(std::mem::size_of::<T>())
                .is_some_and(|bytes| crate::sys::win::writable(ptr as usize, bytes)))
}

/// Copies `count` `f32` samples from a verified-readable pointer, handling unaligned addresses.
///
/// # Safety
///
/// `ptr` must be non-null and readable for `count * size_of::<f32>()` bytes.
pub(super) unsafe fn read_f32_samples(ptr: *const f32, count: usize) -> Vec<f32> {
    if ptr.is_aligned() {
        // SAFETY: Caller guarantees `ptr` is non-null and readable; branch checked alignment.
        unsafe { std::slice::from_raw_parts(ptr, count) }.to_vec()
    } else {
        // SAFETY: Caller guarantees `ptr` is non-null and readable for `count` `f32` values.
        (0..count)
            .map(|i| unsafe { ptr.add(i).read_unaligned() })
            .collect()
    }
}

pub(super) fn read_ring_into(ring: &mut VecDeque<f32>, out: &mut [f32]) -> usize {
    let n = ring.len().min(out.len());
    if n > 0 {
        let (s1, s2) = ring.as_slices();
        let c1 = s1.len().min(n);
        out[..c1].copy_from_slice(&s1[..c1]);
        let c2 = n - c1;
        if c2 > 0 {
            out[c1..n].copy_from_slice(&s2[..c2]);
        }
        ring.drain(..n);
    }
    out[n..].fill(0.0);
    n
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinError {
    Success = 0,
    NoData = 1,
    InitializationFailed = -1,
    UnsupportedVersion = -2,
    UnexpectedState = -3,
    Closed = -4,
    AlreadyInUse = -5,
    ArgumentNull = -11,
    ArgumentTooSmall = -12,
    ArgumentOutOfBounds = -13,
    ArgumentInvalidString = -14,
    ArgumentInvalidHandle = -15,
    ArgumentInvalidId = -16,
    ArgumentInvalidJson = -17,
    ArgumentInvalidCipher = -18,
    ArgumentTooLarge = -19,
    InvalidVersion = -21,
    InvalidAccessKey = -22,
    InvalidUri = -23,
    InvalidToken = -24,
    InvalidEffect = -25,
    InvalidMsgPack = -26,
    InvalidJson = -27,
    TokenRoomRejected = -31,
    TokenMissingCustomer = -32,
    AudioProcessingFailed = -41,
    AudioCodecCreationFailed = -42,
    AudioEncodingFailed = -43,
    AudioDecodingFailed = -44,
    AudioPositionLimitReached = -45,
    AudioVoiceIsolationFailed = -46,
}

impl crate::sys::ffi::FfiDefault for OdinError {
    fn ffi_default() -> Self {
        Self::UnexpectedState
    }
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "mirrors vendor C ABI declarations")
)]
pub enum OdinAudioEvents {
    IsSilentChanged = 1,
    PositionsChanged = 2,
    All = -1,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinNoiseSuppressionLevel {
    #[default]
    None = 0,
    Low = 1,
    Moderate = 2,
    High = 3,
    VeryHigh = 4,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[expect(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinGainControllerVersion {
    #[default]
    Disabled = 0,
    V1 = 1,
    V2 = 2,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinEffectType {
    Vad = 0,
    Apm = 1,
    Vi = 2,
    Custom = 3,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinSocketKind {
    Reliable = 0,
    Unreliable = 1,
}

/// Opaque C handle types (each allocated as a tiny unique sentinel on the heap so pointer
/// identity is guaranteed unique and non-null).
#[repr(C)]
pub struct OdinRoom {
    pub(super) id: usize,
}

#[repr(C)]
pub struct OdinEncoder {
    pub(super) id: usize,
}

#[repr(C)]
pub struct OdinDecoder {
    pub(super) id: usize,
}

#[repr(C)]
pub struct OdinPipeline {
    pub(super) id: usize,
}

#[repr(C)]
pub struct OdinSocket {
    pub(super) id: usize,
}

#[repr(C)]
pub struct OdinTokenGenerator {
    pub(super) access_key: String,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OdinDatagramProperties {
    pub peer_id: u32,
    pub channel_mask: u64,
    pub ssrc_id: u32,
    pub reserved: [u32; 4],
}

pub(super) type OnDatagramFn =
    unsafe extern "C" fn(*mut OdinRoom, *const OdinDatagramProperties, *const u8, u32, *mut c_void);
pub(super) type OnRpcFn = unsafe extern "C" fn(*mut OdinRoom, *const c_char, *mut c_void);
pub(super) type OnSocketFn = unsafe extern "C" fn(*mut OdinSocket, *const u8, u32, *mut c_void);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinRoomEvents {
    pub on_datagram: Option<OnDatagramFn>,
    pub on_rpc: Option<OnRpcFn>,
    pub on_socket: Option<OnSocketFn>,
    pub user_data: *mut c_void,
}

type CipherInitFn = unsafe extern "C" fn(*mut OdinCipher, *mut OdinRoom) -> i32;
type CipherFreeFn = unsafe extern "C" fn(*mut OdinCipher);
type CipherOnEventFn = unsafe extern "C" fn(*mut OdinCipher, *const u8, u32);
type CipherEncryptFn = unsafe extern "C" fn(*mut OdinCipher, *const u8, u32, *mut u8, u32) -> i32;
type CipherDecryptFn =
    unsafe extern "C" fn(*mut OdinCipher, u32, *const u8, u32, *mut u8, u32) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinCipher {
    pub init: Option<CipherInitFn>,
    pub free: Option<CipherFreeFn>,
    pub on_event: Option<CipherOnEventFn>,
    pub encrypt_datagram: Option<CipherEncryptFn>,
    pub decrypt_datagram: Option<CipherDecryptFn>,
    pub encrypt_message: Option<CipherEncryptFn>,
    pub decrypt_message: Option<CipherDecryptFn>,
    pub encrypt_user_data: Option<CipherEncryptFn>,
    pub decrypt_user_data: Option<CipherDecryptFn>,
    pub additional_capacity_datagram: u32,
    pub additional_capacity_message: u32,
    pub additional_capacity_user_data: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinConnectionStats {
    pub udp_tx_datagrams: u64,
    pub udp_tx_bytes: u64,
    pub udp_rx_datagrams: u64,
    pub udp_rx_bytes: u64,
    pub rtt: f32,
    pub packet_loss: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinDecoderStats {
    pub packets_received: u64,
    pub packets_lost: u64,
    pub jitter: f32,
    pub delay: f32,
    pub packet_loss: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OdinPosition {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub type OdinDecoderEventCallback = unsafe extern "C" fn(*mut OdinDecoder, i32, *mut c_void);
pub type OdinEncoderEventCallback = unsafe extern "C" fn(*mut OdinEncoder, i32, *mut c_void);
pub type OdinCustomEffectCallback = unsafe extern "C" fn(*mut f32, u32, *mut bool, *const c_void);
pub type OdinLoggingHook = unsafe extern "C" fn(*const c_char);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinSensitivityConfig {
    pub enabled: bool,
    pub attack_threshold: f32,
    pub release_threshold: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinVadConfig {
    pub voice_activity: OdinSensitivityConfig,
    pub volume_gate: OdinSensitivityConfig,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinApmConfig {
    pub echo_canceller: bool,
    pub high_pass_filter: bool,
    pub transient_suppressor: bool,
    pub noise_suppression_level: OdinNoiseSuppressionLevel,
    pub gain_controller_version: OdinGainControllerVersion,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinViConfig {
    pub enabled: bool,
    pub attenuation_limit_db: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OdinSocketInfo {
    pub room: *mut OdinRoom,
    pub kind: OdinSocketKind,
    pub is_inbound: bool,
    pub remote_peer_id: u32,
    pub label: i32,
    pub priority: i32,
    pub unsent_bytes: u32,
}

thread_local! {
    pub(super) static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

pub(super) fn set_last_error(msg: &str) {
    let cstr = if msg.contains('\0') {
        let clean: String = msg.chars().filter(|&c| c != '\0').collect();
        CString::new(clean).unwrap_or_default()
    } else {
        CString::new(msg).unwrap_or_default()
    };
    LAST_ERROR.with(|cell| {
        *cell.borrow_mut() = cstr;
    });
}

pub(super) fn clear_last_error() {
    LAST_ERROR.with(|cell| {
        *cell.borrow_mut() = CString::default();
    });
}

pub(super) fn err(code: OdinError, msg: &str) -> OdinError {
    set_last_error(msg);
    code
}

// ---- Internal State ----

#[derive(Clone, Copy)]
pub(super) struct RoomCallbacks {
    pub(super) on_datagram: Option<OnDatagramFn>,
    pub(super) on_rpc: Option<OnRpcFn>,
    pub(super) on_socket: Option<OnSocketFn>,
    pub(super) user_data: usize,
}

pub(super) struct RemotePeerV2 {
    pub(super) lan_peer: PeerId,
    pub(super) odin_id: u32,
    pub(super) user_id: String,
}

pub(super) struct RoomV2 {
    pub(super) ptr: usize,
    pub(super) closed: bool,
    pub(super) room_name: String,
    pub(super) voice_room: String,
    pub(super) connection_id: u32,
    pub(super) own_peer_id: u32,
    pub(super) own_user_id: String,
    pub(super) own_user_data: Vec<u8>,
    pub(super) room_user_data: Vec<u8>,
    pub(super) own_pos: [f32; 3],
    pub(super) callbacks: RoomCallbacks,
    pub(super) cipher_ptr: usize,
    pub(super) peers: HashMap<PeerId, RemotePeerV2>,
    pub(super) stats: OdinConnectionStats,
    pub(super) ssrc_id: u32,
}

#[derive(Clone)]
pub(super) enum EffectKind {
    Vad(OdinVadConfig),
    Apm(OdinApmConfig),
    Vi(OdinViConfig),
    Custom {
        callback: OdinCustomEffectCallback,
        user_data: usize,
    },
}

pub(super) struct EffectEntry {
    pub(super) id: u32,
    pub(super) kind: EffectKind,
}

#[derive(Default)]
pub(super) struct PipelineState {
    pub(super) next_effect_id: u32,
    pub(super) effects: Vec<EffectEntry>,
}

impl PipelineState {
    pub(super) fn new() -> Self {
        Self {
            next_effect_id: 1,
            effects: Vec::new(),
        }
    }
}

pub(super) struct EncoderState {
    pub(super) ptr: usize,
    pub(super) pipeline_ptr: usize,
    pub(super) peer_id: u32,
    pub(super) sample_rate: u32,
    pub(super) channels: usize,
    pub(super) pcm_acc: VecDeque<f32>,
    pub(super) out_queue: VecDeque<Vec<u8>>,
    pub(super) positions: BTreeMap<u64, OdinPosition>,
    pub(super) is_silent: bool,
    pub(super) event_filter: i32,
    pub(super) event_cb: Option<(OdinEncoderEventCallback, usize)>,
    pub(super) opus: Option<Box<rusty_opus::OpusEncoder>>,
}

pub(super) struct DecoderState {
    pub(super) ptr: usize,
    pub(super) pipeline_ptr: usize,
    pub(super) sample_rate: u32,
    pub(super) channels: usize,
    pub(super) pcm_out: VecDeque<f32>,
    pub(super) active_channels: u64,
    pub(super) positions: BTreeMap<u64, OdinPosition>,
    pub(super) is_silent: bool,
    pub(super) stats: OdinDecoderStats,
    pub(super) event_filter: i32,
    pub(super) event_cb: Option<(OdinDecoderEventCallback, usize)>,
    pub(super) opus: Option<(usize, Box<rusty_opus::OpusDecoder>)>,
}

pub(super) struct SocketState {
    pub(super) ptr: usize,
    pub(super) room_id: usize,
    pub(super) room_ptr: usize,
    pub(super) kind: OdinSocketKind,
    pub(super) is_inbound: bool,
    pub(super) remote_peer_id: u32,
    pub(super) label: i32,
    pub(super) priority: i32,
    pub(super) send_closed: bool,
}

pub(super) struct DeferredFree {
    pub(super) cipher_ptr: usize,
    pub(super) sockets: Vec<usize>,
    pub(super) room_ptr: usize,
}

pub(super) struct V2State {
    pub(super) initialized: bool,
    pub(super) next_id: usize,
    pub(super) next_conn_id: u32,
    pub(super) rooms: HashMap<usize, RoomV2>,
    pub(super) encoders: HashMap<usize, EncoderState>,
    pub(super) decoders: HashMap<usize, DecoderState>,
    pub(super) pipelines: HashMap<usize, PipelineState>,
    pub(super) sockets: HashMap<usize, SocketState>,
    pub(super) inbound_sockets: HashMap<(usize, u32, i32), usize>,
    pub(super) pump_stop: Option<Arc<AtomicBool>>,
    pub(super) pump_thread: Option<std::thread::JoinHandle<()>>,
    pub(super) deferred_frees: Vec<DeferredFree>,
    pub(super) log_hook: Option<(u32, OdinLoggingHook)>,
}

impl Default for V2State {
    fn default() -> Self {
        Self {
            initialized: false,
            next_id: 1,
            next_conn_id: 1,
            rooms: HashMap::new(),
            encoders: HashMap::new(),
            decoders: HashMap::new(),
            pipelines: HashMap::new(),
            sockets: HashMap::new(),
            inbound_sockets: HashMap::new(),
            pump_stop: None,
            pump_thread: None,
            deferred_frees: Vec::new(),
            log_hook: None,
        }
    }
}

impl V2State {
    pub(super) fn alloc_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    pub(super) fn can_add_room(&self) -> bool {
        self.rooms.len() < MAX_ROOMS
    }

    pub(super) fn can_add_decoder(&self) -> bool {
        self.decoders.len() < MAX_CODECS
    }

    pub(super) fn can_add_encoder(&self) -> bool {
        self.encoders.len() < MAX_CODECS
    }

    pub(super) fn can_add_outbound_socket(&self) -> bool {
        self.sockets.values().filter(|sk| !sk.is_inbound).count() < MAX_OUTBOUND_SOCKETS
    }
}

// ---- Datagram wire format for v2 encoder <-> decoder ----

pub(super) fn pack_v2_audio_datagram(
    peer_id: u32,
    channel_mask: u64,
    channels: u8,
    positions: &BTreeMap<u64, OdinPosition>,
    is_opus: bool,
    payload: &[u8],
) -> Vec<u8> {
    let pos_count = positions.len().min(32);
    let mut out = Vec::with_capacity(4 + 4 + 8 + 1 + 1 + 1 + pos_count * 20 + payload.len());
    out.extend_from_slice(DATAGRAM_MAGIC);
    out.extend_from_slice(&peer_id.to_le_bytes());
    out.extend_from_slice(&channel_mask.to_le_bytes());
    out.push(channels);
    out.push(u8::from(is_opus));
    out.push(pos_count as u8);
    for (&mask, pos) in positions.iter().take(pos_count) {
        out.extend_from_slice(&mask.to_le_bytes());
        out.extend_from_slice(&pos.x.to_le_bytes());
        out.extend_from_slice(&pos.y.to_le_bytes());
        out.extend_from_slice(&pos.z.to_le_bytes());
    }
    out.extend_from_slice(payload);
    out
}

pub(super) struct UnpackedV2Datagram<'a> {
    pub(super) channel_mask: u64,
    pub(super) channels: usize,
    pub(super) is_opus: bool,
    pub(super) positions: BTreeMap<u64, OdinPosition>,
    pub(super) payload: &'a [u8],
}

pub(super) fn unpack_v2_audio_datagram(bytes: &[u8]) -> Option<UnpackedV2Datagram<'_>> {
    if bytes.len() < 19 || &bytes[0..4] != DATAGRAM_MAGIC {
        return None;
    }
    let channel_mask = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let channels = (bytes[16] as usize).clamp(1, 2);
    let is_opus = bytes[17] != 0;
    let pos_count = bytes[18] as usize;
    let header_end = 19usize.checked_add(pos_count.checked_mul(20)?)?;
    if bytes.len() < header_end {
        return None;
    }
    let mut positions = BTreeMap::new();
    let mut cursor = 19;
    for _ in 0..pos_count {
        let mask = u64::from_le_bytes(bytes[cursor..cursor + 8].try_into().ok()?);
        let x = f32::from_le_bytes(bytes[cursor + 8..cursor + 12].try_into().ok()?);
        let y = f32::from_le_bytes(bytes[cursor + 12..cursor + 16].try_into().ok()?);
        let z = f32::from_le_bytes(bytes[cursor + 16..cursor + 20].try_into().ok()?);
        cursor += 20;
        if x.is_finite() && y.is_finite() && z.is_finite() {
            positions.insert(mask, OdinPosition { x, y, z });
        }
    }
    Some(UnpackedV2Datagram {
        channel_mask,
        channels,
        is_opus,
        positions,
        payload: &bytes[header_end..],
    })
}

pub(super) enum PendingV2Call {
    Rpc {
        room_ptr: usize,
        cb: OnRpcFn,
        user_data: usize,
        json: CString,
    },
    Datagram {
        room_ptr: usize,
        cb: OnDatagramFn,
        user_data: usize,
        props: OdinDatagramProperties,
        bytes: Vec<u8>,
        cipher_ptr: usize,
    },
    Socket {
        socket_ptr: usize,
        cb: OnSocketFn,
        user_data: usize,
        bytes: Vec<u8>,
    },
}
