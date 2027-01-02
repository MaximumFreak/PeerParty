//! Voice and data rooms on the LAN core, for the SDKs' voice chat (EOS RTC, see
//! eos/rtc.rs; PlayFab Party chat, see party/chat.rs). There is no voice server on a
//! LAN: a room is a core socket
//! `rtc:<room>` between the copies that joined it. Members announce themselves on the
//! control channel (join, here, leave); audio goes as Opus packets on an unreliable
//! channel (about 3 KB/s per speaker instead of 32 KB/s of raw PCM: it matters over the
//! internet, and to a host with many speakers), and room data (EOS_RTCData) on a
//! reliable one. A frame Opus can't take as it is (a rate or length outside Opus's) still
//! goes as raw 16-bit PCM. Each room keeps one encoder for what it sends and one decoder
//! per speaker it hears (`Opus`); a packet that won't decode is dropped, and a decoder
//! that fails on one starts over.
//!
//! Sound devices: when a game leaves microphone and speakers to the SDK (EOS's
//! default; "manual audio" off), PeerParty does the SDK's part with Windows' waveIn /
//! waveOut (winmm): the microphone at 16 kHz mono in 20 ms frames, sent only while it
//! carries voice (a level gate with a short hang-over), and the room's voices mixed in
//! stereo to the speakers, each at its own volume and place left to right (`set_pan`,
//! for Vivox's positional channels). Which microphone and speakers: the game's choice
//! through its SDK (endpoints.rs), else Windows' default communications devices; a
//! change of choice, or of the default the choice follows, moves the open device. The
//! microphone is opened only while a room wants to send, and closed when none does.
//! `PEERPARTY_VOICE=0` turns the devices off (rooms, data and game-supplied audio still
//! work).
//!
//! The microphone goes through Windows' Voice Capture DSP when it can (aec.rs): echo
//! cancellation against whatever the speakers play, noise suppression and automatic
//! gain, on the same devices. Without it (or with `PEERPARTY_VOICE_AEC=0`) the plain
//! waveIn path below is used.
//!
//! A room can also narrow who it sends to and hears (`set_filters`, for Party's chat
//! permissions), hand a speaker's audio to the game instead of the speakers
//! (`set_no_play`), and send data to chosen members (`send_data_to`). EOS uses none of
//! these, so its rooms behave as before.
//!
//! Who is in a room: whoever says so, among the players this one plays with (the LAN, a
//! room code). A public player is a stranger, and a room's name is no secret (it is a
//! lobby's id, which a search hands out), so one is only let in, and only told the room
//! exists, while the core vouches for them (`Lan::knows`: we invited them, or they are
//! in a lobby with us). `sweep` keeps that up to date as players come into lobbies and
//! leave them.
//!
//! The capture/playback loop is the classic double-buffered waveIn/waveOut
//! pattern from Microsoft's Waveform Audio documentation
//! (learn.microsoft.com/windows/win32/multimedia/waveform-audio).

pub(super) use peerparty_core::sync::traced::Mutex;
pub(super) use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
pub(super) use std::sync::LazyLock;
pub(super) use std::sync::atomic::{AtomicBool, Ordering};
pub(super) use std::time::{Duration, Instant};

pub(super) use peerparty_core::{Event, Lan, PeerId, SendResult};

pub(super) use crate::log;

#[cfg(windows)]
mod aec;
pub(crate) mod agora;
#[cfg(windows)]
mod com;
mod controls;
mod endpoints;
pub(crate) mod odin;
mod pump;
pub(crate) mod vivox;

#[cfg(test)]
use controls::scaled;
pub use controls::{
    choose_device, play_local, send_audio, send_data, send_data_to, set_blocked, set_data_sending,
    set_devices, set_filters, set_no_play, set_pan, set_receiving, set_sending, set_sending_volume,
    set_volume, talking,
};
pub use endpoints::{
    Choice, Endpoint, snapshot, start as watch_devices, version as devices_version,
};
// Vivox's device lists (voice/vivox/x64.rs; there's no 32-bit Vivox stand-in).
#[cfg(target_arch = "x86_64")]
pub use endpoints::{Side, chosen};
pub use pump::{on_event, pump, take};

/// Windows `WAVEFORMATEX` (`mmreg.h` under `pshpack1.h`): 18 bytes with no tail padding.
#[cfg(windows)]
#[repr(C, packed(2))]
pub(super) struct WaveFormatEx {
    pub(super) format_tag: u16,
    pub(super) channels: u16,
    pub(super) samples_per_sec: u32,
    pub(super) avg_bytes_per_sec: u32,
    pub(super) block_align: u16,
    pub(super) bits_per_sample: u16,
    pub(super) cb_size: u16,
}

#[cfg(windows)]
const _: () =
    assert!(size_of::<WaveFormatEx>() == 18 && std::mem::offset_of!(WaveFormatEx, cb_size) == 16);

/// Deterministic, non-zero 32-bit FNV-1a hash used to map PeerIds and account strings to SDK UIDs.
pub(super) fn fnv1a_u32(bytes: impl IntoIterator<Item = u8>) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    if h == 0 { 1 } else { h }
}

/// Shared 50ms-debounced `patch_imports()` helper for x64 voice SDK `looked_up()` hooks.
#[cfg(target_arch = "x86_64")]
pub(super) fn debounced_patch_imports(
    done: &AtomicBool,
    sdk_base: &std::sync::atomic::AtomicUsize,
    last: &Mutex<Option<Instant>>,
) {
    if done.load(Ordering::Relaxed) || sdk_base.load(Ordering::Relaxed) == 0 {
        return;
    }
    {
        let mut guard = crate::sys::lock(last);
        if guard.is_some_and(|t| t.elapsed() < Duration::from_millis(50)) {
            return;
        }
        *guard = Some(Instant::now());
    }
    crate::swap::patch_imports();
    if crate::swap::importers_patched(sdk_base.load(Ordering::Relaxed)) > 0 {
        done.store(true, Ordering::Relaxed);
    }
}

/// Socket name prefix for voice room mesh channels.
pub const SOCKET_PREFIX: &str = "rtc:";
pub(super) const CH_CTRL: u8 = 0;
pub(super) const CH_AUDIO: u8 = 1;
pub(super) const CH_DATA: u8 = 2;
pub(super) const JOIN: u8 = 1;
pub(super) const HERE: u8 = 2;
pub(super) const LEAVE: u8 = 3;
/// Wire tag for uncompressed PCM voice frames.
pub const AUDIO: u8 = 4;
pub(super) const DATA: u8 = 5;
/// An Opus packet: rate (u32), channels (u8), samples per channel (u16), the packet.
pub const OPUS: u8 = 6;
/// A room's events waiting for the game: past this the oldest go (a game that never
/// takes them, or a player sending faster than it does).
pub(super) const EVENTS_MAX: usize = 4096;

/// Device format: 16 kHz mono, 20 ms frames.
pub const DEVICE_RATE: u32 = 16_000;
pub(super) const FRAME: usize = 320;
/// A speaker stops "speaking" this long after its last frame.
pub(super) const SPEAKING_HOLD: Duration = Duration::from_millis(300);

/// Decoded PCM audio frame for a voice room.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Sample rate in Hz.
    pub rate: u32,
    /// Number of interleaved audio channels.
    pub channels: u32,
    /// Interleaved samples, `frames * channels` of them.
    pub samples: Vec<i16>,
}

/// Event emitted for a joined voice room.
#[derive(Clone, Debug, PartialEq)]
pub enum RoomEvent {
    /// A peer joined the room.
    Joined(PeerId),
    /// A peer left the room.
    Left(PeerId),
    /// An audio frame arrived from a peer.
    Audio(PeerId, Frame),
    /// An opaque data message arrived from a peer.
    Data(PeerId, Vec<u8>),
    /// A peer's speaking indicator changed.
    Speaking(PeerId, bool),
}

#[derive(Default)]
pub(super) struct RoomEncoder {
    opus: Opus,
    /// Reusable scratch buffer for gain-scaled outgoing PCM frames.
    scale_buf: Vec<i16>,
}

pub(super) struct Room {
    socket: std::sync::Arc<str>,
    members: BTreeSet<PeerId>,
    events: VecDeque<RoomEvent>,
    sending: bool,
    receiving: bool,
    muted: HashSet<PeerId>,
    data_sending: bool,
    /// The SDK's sound devices are PeerParty's (not "manual audio").
    device_in: bool,
    device_out: bool,
    volume_out: f32,
    /// Our own voice's volume as sent (EOS UpdateSendingVolume), 1 unchanged.
    volume_in: f32,
    peer_volume: HashMap<PeerId, f32>,
    /// Where each speaker sits, -1 (left) to 1 (right).
    peer_pan: HashMap<PeerId, f32>,
    heard: HashMap<PeerId, Instant>,
    /// Only these members get our audio (`None`: all of them).
    send_to: Option<HashSet<PeerId>>,
    /// Only these members' audio is taken in (`None`: all but `muted`).
    hear: Option<HashSet<PeerId>>,
    /// Members whose audio goes to the game only (events), not to the speakers.
    no_play: HashSet<PeerId>,
    /// When we last sent audio, for "talking" indicators.
    last_sent: Option<Instant>,
    /// Public players told of the room since they became known to us (see `sweep`).
    greeted: HashSet<PeerId>,
    /// Members the player blocked: no audio or data either way (EOS BlockParticipant).
    blocked: HashSet<PeerId>,
    /// Per-room encoder + scratch buffer guarded separately from `S` so Opus encoding
    /// and gain scaling do not stall capture, controls, or other rooms.
    /// Lock order: `S` -> `opus_enc` (never reverse).
    opus_enc: std::sync::Arc<Mutex<RoomEncoder>>,
    /// Per-room decoder guarded separately from `S` so Opus decoding does not stall
    /// capture, controls, or other rooms. Lock order: `S` -> `opus_dec` (never reverse).
    opus_dec: std::sync::Arc<Mutex<Opus>>,
}

mod devices;
mod opus;
#[cfg(test)]
mod tests;

#[cfg(any(windows, test))]
use opus::Gate;
use opus::encode_audio_pcm;
pub use opus::{Opus, decode_audio, pan_gains, resample, to_device, to_stereo};

impl Room {
    fn new(socket: std::sync::Arc<str>, device_in: bool, device_out: bool) -> Room {
        Room {
            socket,
            members: BTreeSet::new(),
            events: VecDeque::new(),
            sending: true,
            receiving: true,
            muted: HashSet::new(),
            data_sending: true,
            device_in,
            device_out,
            volume_out: 1.0,
            volume_in: 1.0,
            peer_volume: HashMap::new(),
            peer_pan: HashMap::new(),
            heard: HashMap::new(),
            send_to: None,
            hear: None,
            no_play: HashSet::new(),
            last_sent: None,
            greeted: HashSet::new(),
            blocked: HashSet::new(),
            opus_enc: std::sync::Arc::new(Mutex::new("voice.opus_enc", RoomEncoder::default())),
            opus_dec: std::sync::Arc::new(Mutex::new("voice.opus_dec", Opus::default())),
        }
    }

    /// Whether `p` passes `send_to` and `blocked` filters for outgoing audio.
    fn allows_audio_to(&self, p: PeerId) -> bool {
        self.send_to.as_ref().is_none_or(|t| t.contains(&p)) && !self.blocked.contains(&p)
    }

    /// Who gets our audio.
    #[cfg(test)]
    fn audio_to(&self) -> Vec<PeerId> {
        self.members
            .iter()
            .copied()
            .filter(|p| self.allows_audio_to(*p))
            .collect()
    }

    /// Who gets the room's data.
    fn data_to(&self) -> Vec<PeerId> {
        self.members
            .iter()
            .copied()
            .filter(|p| !self.blocked.contains(p))
            .collect()
    }

    /// Whether a member's audio is taken in.
    fn hears(&self, p: PeerId) -> bool {
        self.receiving
            && self.hear.as_ref().is_none_or(|h| h.contains(&p))
            && !self.muted.contains(&p)
            && !self.blocked.contains(&p)
    }

    fn push_event(&mut self, ev: RoomEvent) {
        if self.events.len() >= EVENTS_MAX {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    fn peer_left(&mut self, peer: PeerId) -> bool {
        crate::sys::lock(&self.opus_dec).forget(&peer);
        self.peer_volume.remove(&peer);
        self.peer_pan.remove(&peer);
        self.muted.remove(&peer);
        self.blocked.remove(&peer);
        self.no_play.remove(&peer);
        if self.heard.remove(&peer).is_some() {
            self.push_event(RoomEvent::Speaking(peer, false));
        }
        let left = self.members.remove(&peer);
        if left {
            self.push_event(RoomEvent::Left(peer));
        }
        left
    }
}

#[derive(Default)]
pub(super) struct State {
    rooms: HashMap<String, Room>,
    /// When `sweep` last ran.
    swept: Option<Instant>,
}

/// How often `sweep` looks at who the public players in and around the rooms are.
pub(super) const SWEEP_EVERY: Duration = Duration::from_millis(500);
/// An audio frame's sample rate and channel count as a peer may give them: anything a
/// microphone or a game's mixer produces, and nothing that makes resampling one frame
/// cost what a second of sound should.
pub(super) const RATES: std::ops::RangeInclusive<u32> = 8_000..=96_000;
pub(super) const MAX_CHANNELS: u32 = 8;

pub(super) static S: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new("voice.s", Default::default()));

pub(super) fn socket(room: &str) -> String {
    format!("{SOCKET_PREFIX}{room}")
}

/// The player's own switches from the overlay, over every room of every SDK: their
/// microphone off (nothing they say goes out), and players they don't want to hear.
pub(super) static MIC_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(super) static HAS_MUTED: AtomicBool = AtomicBool::new(false);
pub(super) static PLAYER_MUTED: LazyLock<Mutex<HashSet<PeerId>>> =
    LazyLock::new(|| Mutex::new("voice.player_muted", Default::default()));

/// The overlay's microphone switch.
pub fn set_mic(on: bool) {
    MIC_OFF.store(!on, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether the overlay microphone switch is enabled.
pub fn mic_on() -> bool {
    !MIC_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

/// The overlay's "Mute their voice" for `peer`.
pub fn set_player_muted(peer: PeerId, muted: bool) {
    {
        let mut m = crate::sys::lock(&PLAYER_MUTED);
        if muted {
            if m.len() < 1024 {
                m.insert(peer);
            }
        } else {
            m.remove(&peer);
        }
        HAS_MUTED.store(!m.is_empty(), Ordering::Release);
    }
    if muted {
        devices::drop_peer(peer);
    }
}

/// Returns whether `peer` is muted via the overlay.
pub fn player_muted(peer: PeerId) -> bool {
    if !HAS_MUTED.load(Ordering::Acquire) {
        return false;
    }
    crate::sys::lock(&PLAYER_MUTED).contains(&peer)
}

#[cfg(target_pointer_width = "64")]
pub(crate) use crate::sys::lock_order::lock_sdk;

/// Whether any voice room is joined (the overlay shows its voice switches then).
pub fn in_use() -> bool {
    !crate::sys::lock(&S).rooms.is_empty()
}

/// Returns whether voice capture and playback devices are permitted for this copy.
pub fn devices_allowed() -> bool {
    crate::config::HookConfig::global().net.voice != Some(false) && !quiet_copy()
}

/// A split-screen session's copies share one microphone and one set of speakers: the
/// first player's copy speaks and listens for the PC. The others don't open the devices,
/// send no voice (a game reading the microphone itself would send the same voice again)
/// and play none (it would come out of the same speakers again, and feed back into the
/// microphone); their rooms, data and who's speaking still work.
pub(super) fn quiet_copy() -> bool {
    #[cfg(windows)]
    {
        crate::window::session_slot().is_some_and(|s| s != 0)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether `peer`'s voice is this PC's own already: another copy in the same
/// split-screen session, in the same room as the player.
pub(super) fn same_room_here(peer: PeerId) -> bool {
    #[cfg(windows)]
    {
        crate::window::session_slot().is_some() && crate::ipc::on_this_pc(peer)
    }
    #[cfg(not(windows))]
    {
        let _ = peer;
        false
    }
}

pub(super) fn send(
    lan: &Lan,
    peer: PeerId,
    room: &str,
    ch: u8,
    data: &[u8],
    reliable: bool,
) -> SendResult {
    send_sock(lan, peer, &socket(room), ch, data, reliable)
}

pub(super) fn send_sock(
    lan: &Lan,
    peer: PeerId,
    sock: &str,
    ch: u8,
    data: &[u8],
    reliable: bool,
) -> SendResult {
    lan.send(
        peer,
        sock,
        ch,
        data,
        peerparty_core::SendOpts::reliable(reliable).with_allow_delayed(reliable),
    )
}

/// Joins `room` and tells every LAN player; the ones in it answer.
pub fn join(lan: &Lan, room: &str, device_in: bool, device_out: bool) {
    let sock: std::sync::Arc<str> = {
        let mut s = crate::sys::lock(&S);
        if s.rooms.contains_key(room) {
            return;
        }
        let sock: std::sync::Arc<str> = std::sync::Arc::from(socket(room));
        s.rooms.insert(
            room.to_string(),
            Room::new(
                std::sync::Arc::clone(&sock),
                device_in && devices_allowed(),
                device_out && devices_allowed(),
            ),
        );
        sock
    };
    for (peer, _) in lan.peers() {
        // A stranger hears of the room from `sweep`, once there is reason to tell them.
        if !matches!(
            lan.peer_trust(peer),
            Some(peerparty_core::Trust::Lan | peerparty_core::Trust::Room)
        ) {
            continue;
        }
        // Also answers a room channel the peer asked for while nobody here listened.
        lan.accept(peer, &sock);
        send_sock(lan, peer, &sock, CH_CTRL, &[JOIN], true);
    }
    crate::sys::lock(&S).swept = None;
    log!(
        "voice joined room {room} (devices: in={device_in} out={device_out}, allowed={})",
        devices_allowed()
    );
    #[cfg(windows)]
    if quiet_copy() {
        log!(
            "voice: split-screen player {}: the PC's microphone and speakers are player 1's; this copy sends and plays no voice",
            crate::window::session_slot().unwrap_or(0) + 1
        );
    }
    devices::update();
}

/// Leaves `room`, notifying current members and dropping device state.
pub fn leave(lan: &Lan, room: &str) -> bool {
    let Some(r) = crate::sys::lock(&S).rooms.remove(room) else {
        return false;
    };
    for peer in &r.members {
        send(lan, *peer, room, CH_CTRL, &[LEAVE], true);
    }
    log!("voice left room {room}");
    devices::drop_room(room);
    devices::update();
    true
}

/// Returns whether this process has joined `room`.
pub fn joined(room: &str) -> bool {
    crate::sys::lock(&S).rooms.contains_key(room)
}

/// Returns the names of all currently joined voice rooms.
pub fn rooms() -> Vec<String> {
    crate::sys::lock(&S).rooms.keys().cloned().collect()
}

/// Returns the peers currently present in `room`.
pub fn members(room: &str) -> Vec<PeerId> {
    crate::sys::lock(&S)
        .rooms
        .get(room)
        .map(|r| r.members.iter().copied().collect())
        .unwrap_or_default()
}

pub(super) fn with_room<T>(room: &str, f: impl FnOnce(&mut Room) -> T) -> Option<T> {
    crate::sys::lock(&S).rooms.get_mut(room).map(f)
}
