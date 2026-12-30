//! PlayFab Party chat on the LAN: chat controls, text chat and voice chat.
//!
//! A local chat control that the game connects to a network is announced on the
//! network's LAN lobby as member attributes (`cc` = its entity id, `ccl` = its
//! language); the other copies show it as a remote chat control (created, then joined
//! to that network), the way they show endpoints. Voice and text ride the voice room
//! `party:<guid>` of voice.rs (core socket `rtc:party:<guid>`): audio as raw PCM
//! frames, text as reliable room data sent only to the targeted copies.
//!
//! What follows Party.h:
//! - Chat permissions (`PartyChatControlSetPermissions`) default to none and both
//!   sides must agree: the sender only sends audio to chat controls it gave
//!   `SEND_MICROPHONE_AUDIO`, the receiver only takes audio from those it gave
//!   `RECEIVE_MICROPHONE_AUDIO` (and hasn't muted), and text is only delivered to
//!   receivers that gave the sender `RECEIVE_TEXT` (and haven't muted its text).
//! - `PartyChatControlSendText` to a local target fails synchronously; text reaches a
//!   target only through a network both are connected to.
//! - Audio devices (`PartyChatControlSetAudioInput/Output`): the system default, the
//!   platform user's default (Windows' default communications device) or a device by
//!   its endpoint id (manual) moves voice.rs's microphone or speakers there, and the
//!   selection's device id is that endpoint's; the state is "not found" when Windows
//!   has no such device or `PEERPARTY_VOICE=0`. The microphone only opens while a
//!   connected chat control has an input selected and isn't muted.
//! - Audio manipulation streams: the capture sink (game-made voice, sent like the
//!   microphone), the render sink (game-mixed audio to the speakers) and remote voice
//!   source streams (a remote chat control's voice handed to the game as 24 kHz mono
//!   16-bit, 40 ms buffers, instead of being played).
//!
//! Not carried: transcription (`SetTranscriptionOptions` with transcription turned on
//! reports unsupported; no transcriptions arrive), translation and text filtering (the
//! options are kept, text arrives as sent), text-to-speech (no profiles; synthesizing
//! reports unsupported), a local chat control's own voice stream, remote chat
//! indicators "no remote input" / "remote input muted", and noise suppression.
//!
//! References: Party_c.h / Party.h from the PlayFab Party C++ SDK for Windows
//! (nuget.org/packages/Microsoft.PlayFab.PlayFabParty.Cpp.Windows, 1.7.11 and 1.10.12;
//! the chat structs are the same in both) and the reference docs
//! (learn.microsoft.com/gaming/playfab/features/multiplayer/networking/reference);
//! PlayFab's open-source Unity plugin (github.com/PlayFab/PlayFabPartyUnity,
//! PartyCSharpSDK/Interop and PlayFabMultiplayerManager.cs) for the order games call
//! things in: create chat control, set audio input/output, connect it after creating
//! the endpoint, set permissions on each remote chat control as it's created; and the
//! PlayFabParty demo (github.com/PlayFab/PlayFabParty, NetworkManager.cpp) for text
//! sent to every remote chat control from `PartyGetChatControls`.

mod controls;
mod streams;
#[cfg(test)]
mod tests;
mod types;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CString, c_char};
use std::sync::Arc;

use peerparty_core::{Attr, Lan, PeerId, Value};

use self::controls::*;
use self::streams::*;
use self::types::*;
pub(super) use self::types::{CHAT_KEY, CHAT_LANGUAGE_KEY};
use super::{
    CANCELED_BY_TITLE, DataBuffer, E_BAD_ARG, E_BAD_HANDLE, E_NO_BUFFER, E_UNSUPPORTED,
    NETWORK_NO_LONGER_EXISTS, OK, REASON_REQUESTED, STATE, SUCCEEDED, State, cstring, handle, put,
    text, trace,
};
use crate::log;
use crate::net;
use crate::voice::{self, Frame, RoomEvent};

// ---- PeerParty's chat objects ----

struct Selection {
    ty: u32,
    context: Arc<CString>,
    device_id: Arc<CString>,
    state: u32,
}

impl Selection {
    fn none(pool: &mut HashSet<Arc<CString>>) -> Self {
        let empty = intern_cstr(pool, "");
        Selection {
            ty: SELECTION_NONE,
            context: Arc::clone(&empty),
            device_id: empty,
            state: DEVICE_NONE,
        }
    }
}

/// Interns `s` into `pool` so every raw pointer handed to the game stays valid until cleanup
/// and repeated identical strings reuse the same allocation.
fn intern_cstr(pool: &mut HashSet<Arc<CString>>, s: &str) -> Arc<CString> {
    let key = Arc::new(cstring(s));
    if let Some(existing) = pool.get(&key) {
        return Arc::clone(existing);
    }
    pool.insert(Arc::clone(&key));
    key
}

pub(super) struct Chat {
    pub device: usize,
    /// None for our own (local) chat controls.
    pub peer: Option<PeerId>,
    user: usize,
    entity: CString,
    entity_type: CString,
    language: Arc<CString>,
    /// Networks it's connected to (local) or seen in (remote).
    pub networks: Vec<usize>,
    // Local chat controls only:
    permissions: HashMap<usize, u32>,
    input: Selection,
    output: Selection,
    input_muted: bool,
    audio_muted: HashSet<usize>,
    text_muted: HashSet<usize>,
    volumes: HashMap<usize, f32>,
    bitrate: u32,
    transcription: u32,
    text_options: u32,
    voice_options: u32,
    capture: Option<usize>,
    render: Option<usize>,
    /// Interned strings handed to the game; kept until cleanup so raw pointers stay valid.
    retired: HashSet<Arc<CString>>,
    // Remote chat controls only:
    voice: Option<usize>,
    talking: bool,
}

impl Chat {
    fn new(device: usize, peer: Option<PeerId>, user: usize, entity: &str, language: &str) -> Self {
        let mut retired = HashSet::new();
        let lang = intern_cstr(&mut retired, language);
        let input = Selection::none(&mut retired);
        let output = Selection::none(&mut retired);
        Chat {
            device,
            peer,
            user,
            entity: cstring(entity),
            entity_type: cstring(ENTITY_TYPE),
            language: lang,
            networks: Vec::new(),
            permissions: HashMap::new(),
            input,
            output,
            input_muted: false,
            audio_muted: HashSet::new(),
            text_muted: HashSet::new(),
            volumes: HashMap::new(),
            bitrate: 0,
            transcription: 0,
            text_options: 0,
            voice_options: 0,
            capture: None,
            render: None,
            retired,
            voice: None,
            talking: false,
        }
    }

    /// Whether this remote chat control is the one `entity` names.
    pub fn is(&self, entity: &str) -> bool {
        self.entity.as_bytes() == entity.as_bytes()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum StreamKind {
    Voice,
    Capture,
    Render,
}

pub(super) struct Stream {
    chat: usize,
    kind: StreamKind,
    format: Box<AudioFormat>,
    config: Box<StreamConfig>,
    /// Voice streams: full 40 ms buffers waiting, the part of the next one, and the
    /// buffers the game holds until it returns them.
    queue: VecDeque<Vec<i16>>,
    partial: Vec<i16>,
    lent: HashMap<usize, Vec<i16>>,
    max_buffers: usize,
    dropped: u64,
}

impl Stream {
    fn new(chat: usize, kind: StreamKind, format: AudioFormat, max_total_ms: u32) -> Self {
        let format = Box::new(format);
        let config = Box::new(StreamConfig {
            format: &*format as *const AudioFormat as usize,
            max_total_ms,
        });
        Stream {
            chat,
            kind,
            format,
            config,
            queue: VecDeque::new(),
            partial: Vec::new(),
            lent: HashMap::new(),
            max_buffers: (max_total_ms / 40).clamp(1, MAX_STREAM_BUFFERS) as usize,
            dropped: 0,
        }
    }

    /// Voice for the game, in Party's 40 ms buffers; a full queue drops the newest.
    fn feed(&mut self, samples: &[i16]) {
        self.partial.extend_from_slice(samples);
        let mut cursor = 0;
        while let Some(slice) = self.partial.get(cursor..cursor + BUFFER_SAMPLES) {
            if self.queue.len() + self.lent.len() < self.max_buffers {
                self.queue.push_back(slice.to_vec());
            } else {
                self.dropped += 1;
            }
            cursor += BUFFER_SAMPLES;
        }
        if cursor == self.partial.len() {
            self.partial.clear();
        } else if cursor > 0 {
            self.partial.drain(..cursor);
        }
    }
}

/// Party's fixed formats: remote voice is 24 kHz mono 16-bit, local (capture) voice
/// 24 kHz mono 32-bit float, both non-interleaved.
fn voice_format(float: bool) -> AudioFormat {
    AudioFormat {
        samples_per_second: VOICE_RATE,
        channel_mask: 0,
        channel_count: 1,
        bits_per_sample: if float { 32 } else { 16 },
        sample_type: if float { SAMPLE_FLOAT } else { SAMPLE_INTEGER },
        interleaved: 0,
    }
}

fn format_supported(f: &AudioFormat) -> bool {
    (8_000..=48_000).contains(&f.samples_per_second)
        && (1..=64).contains(&f.channel_count)
        && matches!(
            (f.sample_type, f.bits_per_sample),
            (SAMPLE_FLOAT, 32) | (SAMPLE_INTEGER, 16) | (SAMPLE_INTEGER, 32)
        )
}

/// A buffer the game submitted, as interleaved 16-bit PCM.
fn to_frame(f: &AudioFormat, bytes: &[u8]) -> Frame {
    let samples: Vec<i16> = match (f.sample_type, f.bits_per_sample) {
        (SAMPLE_FLOAT, 32) => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| (f32::from_le_bytes(c) * 32767.0).clamp(-32768.0, 32767.0) as i16)
            .collect(),
        (SAMPLE_INTEGER, 16) => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| i16::from_le_bytes(c))
            .collect(),
        (SAMPLE_INTEGER, 32) => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| (i32::from_le_bytes(c) >> 16) as i16)
            .collect(),
        _ => Vec::new(),
    };
    let ch = f.channel_count.max(1) as usize;
    let samples = if ch > 1 && f.interleaved == 0 {
        // Planar: all of channel 0, then channel 1...
        let n = samples.len() / ch;
        (0..n * ch)
            .filter_map(|i| samples.get((i % ch) * n + i / ch).copied())
            .collect()
    } else {
        samples
    };
    Frame {
        rate: f.samples_per_second,
        channels: ch as u32,
        samples,
    }
}

fn room_of(guid: &str) -> String {
    format!("{ROOM_PREFIX}{guid}")
}

/// Chat text on the wire: kind, text length, text, then the attached data.
fn encode_text(text: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + text.len() + data.len());
    out.push(TEXT_MESSAGE);
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(data);
    out
}

fn decode_text(b: &[u8]) -> Option<(String, Vec<u8>)> {
    let (&kind, rest) = b.split_first()?;
    if kind != TEXT_MESSAGE {
        return None;
    }
    let (len_bytes, body) = rest.split_first_chunk::<4>()?;
    let n = u32::from_le_bytes(*len_bytes) as usize;
    let (text_bytes, data_bytes) = body.split_at_checked(n)?;
    Some((
        String::from_utf8_lossy(text_bytes).into_owned(),
        data_bytes.to_vec(),
    ))
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultLocaleName(name: *mut u16, len: i32) -> i32;
}

/// The user's language as Windows has it (BCP 47, say en-AU), Party's default.
fn default_language() -> String {
    #[cfg(windows)]
    {
        let mut buf = [0u16; 85];
        // SAFETY: `buf` is a writable 85-element UTF-16 buffer matching `buf.len()`.
        let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        if n > 1
            && let Some(slice) = buf.get(..(n - 1) as usize)
        {
            return String::from_utf16_lossy(slice);
        }
    }
    "en-US".into()
}

// ---- chat state, kept in party.rs's State ----

impl State {
    pub(super) fn forgotten(&self, h: usize) -> bool {
        self.forget.contains(&h) || self.in_flight.iter().any(|b| b.forget.contains(&h))
    }

    /// The remote chat control `peer` announced as `entity`, made if new.
    pub(super) fn remote_chat_for(
        &mut self,
        peer: PeerId,
        entity: &str,
        language: &str,
        device: usize,
    ) -> (usize, bool) {
        let found = self
            .chats
            .iter()
            .find(|(h, c)| c.peer == Some(peer) && c.is(entity) && !self.forgotten(**h))
            .map(|(h, _)| *h);
        if let Some(h) = found {
            return (h, false);
        }
        let h = handle();
        self.chats
            .insert(h, Chat::new(device, Some(peer), 0, entity, language));
        self.chat_order.push(h);
        (h, true)
    }

    pub(super) fn remote_chat_created(&mut self, chat: usize) {
        self.push(ChatCreated {
            ty: CHAT_CONTROL_CREATED,
            chat,
        });
    }

    /// A chat control is now in `net` (local after connecting, remote when seen).
    pub(super) fn chat_joined(&mut self, net: usize, chat: usize) {
        if let Some(c) = self.chats.get_mut(&chat) {
            c.networks.push(net);
        }
        self.push(ChatJoinedNetwork {
            ty: CHAT_CONTROL_JOINED_NETWORK,
            network: net,
            chat,
        });
    }

    /// A remote chat control left `net`; once it's in no network it's destroyed.
    pub(super) fn remote_chat_left(&mut self, net: usize, chat: usize, reason: u32) {
        if let Some(n) = self.networks.get_mut(&net) {
            n.chats.retain(|c| *c != chat);
        }
        self.push(ChatLeftNetwork {
            ty: CHAT_CONTROL_LEFT_NETWORK,
            reason,
            detail: 0,
            network: net,
            chat,
        });
        let Some(c) = self.chats.get_mut(&chat) else {
            return;
        };
        c.networks.retain(|n| *n != net);
        if !c.networks.is_empty() {
            return;
        }
        let voice = c.voice.take();
        self.push(ChatDestroyed {
            ty: CHAT_CONTROL_DESTROYED,
            chat,
            reason,
            detail: 0,
        });
        self.forget.push(chat);
        self.forget.extend(voice);
        // Our settings for it go with it.
        for l in self.chats.values_mut() {
            l.permissions.remove(&chat);
            l.audio_muted.remove(&chat);
            l.text_muted.remove(&chat);
            l.volumes.remove(&chat);
        }
    }

    /// Announces the network's first connected local chat control (or none) to the
    /// other copies.
    fn advertise(&self, lan: &Lan, net: usize) {
        let Some(n) = self.networks.get(&net) else {
            return;
        };
        let r = match n.local_chats.first().and_then(|c| self.chats.get(c)) {
            Some(c) => {
                let attrs = [
                    Attr {
                        key: CHAT_KEY.into(),
                        value: Value::Str(c.entity.to_string_lossy().into_owned()),
                        public: true,
                    },
                    Attr {
                        key: CHAT_LANGUAGE_KEY.into(),
                        value: Value::Str(c.language.to_string_lossy().into_owned()),
                        public: true,
                    },
                ];
                lan.update(&n.guid, None, &attrs, &[])
            }
            None => lan.update(
                &n.guid,
                None,
                &[],
                &[CHAT_KEY.to_string(), CHAT_LANGUAGE_KEY.to_string()],
            ),
        };
        if let Err(e) = r {
            log!("party-lan chat announcement on {}: {e:?}", n.guid);
        }
    }

    fn connect_chat(&mut self, lan: &Lan, net: usize, chat: usize, async_id: usize) {
        let Some(n) = self.networks.get_mut(&net) else {
            return;
        };
        let room = room_of(&n.guid);
        n.local_chats.push(chat);
        let guid = n.guid.clone();
        if !voice::joined(&room) {
            voice::join(lan, &room, false, false);
        }
        self.advertise(lan, net);
        self.push(ConnectChatCompleted {
            ty: CONNECT_CHAT_CONTROL_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            network: net,
            chat,
            async_id,
        });
        self.chat_joined(net, chat);
        log!("party-lan chat control connected to network {guid}");
        self.reconcile(lan, net);
        self.apply_audio(net);
    }

    /// A local chat control leaves `net` (disconnected, destroyed, or the network ended).
    fn disconnect_chat(&mut self, lan: &Lan, net: usize, chat: usize, reason: u32) {
        let Some(n) = self.networks.get_mut(&net) else {
            return;
        };
        n.local_chats.retain(|c| *c != chat);
        let room = room_of(&n.guid);
        let guid = n.guid.clone();
        let none_left = n.local_chats.is_empty();
        if let Some(c) = self.chats.get_mut(&chat) {
            c.networks.retain(|x| *x != net);
        }
        self.push(ChatLeftNetwork {
            ty: CHAT_CONTROL_LEFT_NETWORK,
            reason,
            detail: 0,
            network: net,
            chat,
        });
        self.advertise(lan, net);
        if none_left {
            voice::leave(lan, &room);
        } else {
            self.apply_audio(net);
        }
        log!("party-lan chat control left network {guid}");
    }

    /// The network connected: chat controls the game connected early follow it in.
    pub(super) fn chats_network_connected(&mut self, lan: &Lan, net: usize) {
        let pending = match self.networks.get_mut(&net) {
            Some(n) => std::mem::take(&mut n.pending_chats),
            None => return,
        };
        for (chat, async_id) in pending {
            if self.chats.contains_key(&chat) && !self.forgotten(chat) {
                self.connect_chat(lan, net, chat, async_id);
            }
        }
    }

    /// The network failed or ended: chat connections waiting for it fail, connected
    /// local chat controls leave it.
    pub(super) fn chats_network_ended(&mut self, lan: &Lan, net: usize, reason: u32) {
        let Some(n) = self.networks.get_mut(&net) else {
            return;
        };
        let pending = std::mem::take(&mut n.pending_chats);
        let local = n.local_chats.clone();
        let room = room_of(&n.guid);
        for (chat, async_id) in pending {
            self.push(ConnectChatCompleted {
                ty: CONNECT_CHAT_CONTROL_COMPLETED,
                result: NETWORK_NO_LONGER_EXISTS,
                detail: 0,
                network: net,
                chat,
                async_id,
            });
        }
        for chat in local {
            self.disconnect_chat(lan, net, chat, reason);
        }
        voice::leave(lan, &room);
    }

    /// Leaves every network's voice room (PartyCleanup).
    pub(super) fn chats_cleanup(&self, lan: &Lan) {
        for n in self.networks.values() {
            voice::leave(lan, &room_of(&n.guid));
        }
    }

    /// Tells the network's voice room who may hear us and whom we hear, from the
    /// connected local chat controls' permissions, mutes, volumes, devices and streams.
    pub(super) fn apply_audio(&self, net: usize) {
        let Some(n) = self.networks.get(&net) else {
            return;
        };
        let room = room_of(&n.guid);
        if !voice::joined(&room) {
            return;
        }
        let mut send_to = HashSet::new();
        let mut hear = HashSet::new();
        let mut no_play = HashSet::new();
        let (mut device_in, mut device_out, mut sending) = (false, false, false);
        for l in &n.local_chats {
            let Some(lc) = self.chats.get(l) else {
                continue;
            };
            let input_on = lc.input.state == DEVICE_INITIALIZED;
            device_in |= input_on && lc.capture.is_none() && !lc.input_muted;
            device_out |= lc.output.state == DEVICE_INITIALIZED;
            sending |= (input_on || lc.capture.is_some()) && !lc.input_muted;
            for r in &n.chats {
                let Some(rc) = self.chats.get(r) else {
                    continue;
                };
                let Some(peer) = rc.peer else { continue };
                let perm = lc.permissions.get(r).copied().unwrap_or(0);
                if perm & SEND_MICROPHONE_AUDIO != 0 {
                    send_to.insert(peer);
                }
                if perm & RECEIVE_MICROPHONE_AUDIO != 0 && !lc.audio_muted.contains(r) {
                    hear.insert(peer);
                    let v = lc.volumes.get(r).copied().unwrap_or(1.0);
                    voice::set_volume(&room, Some(peer), v * 50.0);
                }
                if rc.voice.is_some() {
                    no_play.insert(peer);
                }
            }
        }
        voice::set_filters(&room, Some(send_to), Some(hear));
        voice::set_no_play(&room, no_play);
        voice::set_sending(&room, sending);
        voice::set_devices(&room, device_in, device_out);
    }

    /// Live networks only: one left but not yet forgotten can share a room with the one
    /// the game rejoined, and would set it as an empty network's.
    fn apply_all(&self) {
        for net in self.networks.keys().filter(|h| !self.forgotten(**h)) {
            self.apply_audio(*net);
        }
    }

    fn text_arrived(&mut self, net: usize, peer: PeerId, bytes: &[u8]) {
        let Some((text, data)) = decode_text(bytes) else {
            return;
        };
        let Some(n) = self.networks.get(&net) else {
            return;
        };
        let sender = n
            .chats
            .iter()
            .copied()
            .find(|c| self.chats.get(c).is_some_and(|x| x.peer == Some(peer)));
        let Some(sender) = sender else {
            log!("party-lan chat text from a player without a chat control here; dropped");
            return;
        };
        let receivers: Vec<usize> = n
            .local_chats
            .iter()
            .copied()
            .filter(|l| {
                self.chats.get(l).is_some_and(|lc| {
                    lc.permissions.get(&sender).copied().unwrap_or(0) & RECEIVE_TEXT != 0
                        && !lc.text_muted.contains(&sender)
                })
            })
            .collect();
        trace("chat text received", || {
            format!(
                "{} chars, {} data bytes, {} receivers",
                text.chars().count(),
                data.len(),
                receivers.len()
            )
        });
        if receivers.is_empty() {
            return;
        }
        let Some(language) = self.chats.get(&sender).map(|c| c.language.as_ref().clone()) else {
            return;
        };
        let count = receivers.len() as u32;
        let size = data.len() as u32;
        self.push_full(
            TextReceived {
                ty: CHAT_TEXT_RECEIVED,
                sender,
                receiver_count: count,
                receivers: 0,
                language: 0,
                text: 0,
                data_size: size,
                data: 0,
                translation_count: 0,
                translations: 0,
                options: 0,
                original_text: 0,
                detail: 0,
            },
            data,
            receivers,
            vec![cstring(&text), language],
            |c, b, p, t| {
                c.receivers = p;
                c.data = if size == 0 { 0 } else { b };
                c.text = t.first().copied().unwrap_or(0);
                c.language = t.get(1).copied().unwrap_or(0);
            },
        );
    }

    fn voice_arrived(&mut self, peer: PeerId, f: &Frame) {
        let chats = &self.chats;
        let streams = &mut self.streams;
        let mut samples = None;
        for c in chats.values() {
            if c.peer == Some(peer)
                && let Some(s) = c.voice
                && let Some(st) = streams.get_mut(&s)
            {
                let resampled = samples.get_or_insert_with(|| voice::resample(f, VOICE_RATE));
                st.feed(resampled);
            }
        }
    }
}

/// Room traffic for the networks our chat controls are in: text becomes state
/// changes, voice feeds voice streams and talking indicators.
pub(super) fn pump_chat(s: &mut State, lan: &Lan) {
    voice::pump(lan);
    // Live networks only (see `apply_all`): a left one would take the rejoined one's text.
    let nets: Vec<(usize, String)> = s
        .networks
        .iter()
        .filter(|(h, _)| !s.forgotten(**h))
        .map(|(h, n)| (*h, room_of(&n.guid)))
        .collect();
    for (net, room) in nets {
        if !voice::joined(&room) {
            continue;
        }
        for ev in voice::take(&room) {
            match ev {
                RoomEvent::Data(peer, bytes) => s.text_arrived(net, peer, &bytes),
                RoomEvent::Audio(peer, f) => s.voice_arrived(peer, &f),
                RoomEvent::Speaking(peer, on) => {
                    for c in s.chats.values_mut().filter(|c| c.peer == Some(peer)) {
                        c.talking = on;
                    }
                }
                RoomEvent::Left(peer) => {
                    for c in s.chats.values_mut().filter(|c| c.peer == Some(peer)) {
                        c.talking = false;
                    }
                }
                RoomEvent::Joined(_) => {}
            }
        }
    }
}

// ---- the exports ----

crate::playfab::common::pf_exports! {
    "PartyGetChatControls" => get_chat_controls,
    "PartyDeviceGetChatControls" => device_get_chat_controls,
    "PartyNetworkGetChatControls" => network_get_chat_controls,
    "PartyDeviceCreateChatControl" => create_chat_control,
    "PartyDeviceDestroyChatControl" => destroy_chat_control,
    "PartyNetworkConnectChatControl" => connect_chat_control,
    "PartyNetworkDisconnectChatControl" => disconnect_chat_control,
    "PartyChatControlGetLocalUser" => get_local_user,
    "PartyChatControlSetPermissions" => set_permissions,
    "PartyChatControlGetPermissions" => get_permissions,
    "PartyChatControlSendText" => send_text,
    "PartyChatControlSetAudioInput" => set_audio_input,
    "PartyChatControlSetAudioOutput" => set_audio_output,
    "PartyChatControlGetAudioInput" => get_audio_input,
    "PartyChatControlGetAudioOutput" => get_audio_output,
    "PartyChatControlPopulateAvailableTextToSpeechProfiles" => populate_tts_profiles,
    "PartyChatControlGetAvailableTextToSpeechProfiles" => get_tts_profiles,
    "PartyChatControlGetTextToSpeechProfile" => get_tts_profile,
    "PartyChatControlSetLanguage" => set_language,
    "PartyChatControlGetLanguage" => get_language,
    "PartyChatControlSetTranscriptionOptions" => set_transcription_options,
    "PartyChatControlGetTranscriptionOptions" => get_transcription_options,
    "PartyChatControlSetTextChatOptions" => set_text_chat_options,
    "PartyChatControlGetTextChatOptions" => get_text_chat_options,
    "PartyChatControlSetAudioRenderVolume" => set_render_volume,
    "PartyChatControlGetAudioRenderVolume" => get_render_volume,
    "PartyChatControlSetAudioInputMuted" => set_input_muted,
    "PartyChatControlGetAudioInputMuted" => get_input_muted,
    "PartyChatControlSetIncomingAudioMuted" => set_incoming_audio_muted,
    "PartyChatControlGetIncomingAudioMuted" => get_incoming_audio_muted,
    "PartyChatControlSetIncomingTextMuted" => set_incoming_text_muted,
    "PartyChatControlGetIncomingTextMuted" => get_incoming_text_muted,
    "PartyChatControlSetVoiceAudioOptions" => set_voice_audio_options,
    "PartyChatControlGetVoiceAudioOptions" => get_voice_audio_options,
    "PartyChatControlGetLocalChatIndicator" => get_local_chat_indicator,
    "PartyChatControlGetChatIndicator" => get_chat_indicator,
    "PartyChatControlSetAudioEncoderBitrate" => set_bitrate,
    "PartyChatControlGetAudioEncoderBitrate" => get_bitrate,
    "PartyChatControlIsLocal" => is_local,
    "PartyChatControlGetDevice" => get_device,
    "PartyChatControlGetEntityId" => get_entity_id,
    "PartyChatControlGetEntityType" => get_entity_type,
    "PartyChatControlGetNetworks" => get_networks,
    "PartyChatControlConfigureAudioManipulationVoiceStream" => configure_voice_stream,
    "PartyChatControlConfigureAudioManipulationCaptureStream" => configure_capture_stream,
    "PartyChatControlConfigureAudioManipulationRenderStream" => configure_render_stream,
    "PartyChatControlGetAudioManipulationVoiceStream" => get_voice_stream,
    "PartyChatControlGetAudioManipulationCaptureStream" => get_capture_stream,
    "PartyChatControlGetAudioManipulationRenderStream" => get_render_stream,
    "PartyAudioManipulationSourceStreamGetConfiguration" | "PartyAudioManipulationSinkStreamGetConfiguration" => stream_get_configuration,
    "PartyAudioManipulationSourceStreamGetFormat" | "PartyAudioManipulationSinkStreamGetFormat" => stream_get_format,
    "PartyAudioManipulationSourceStreamGetAvailableBufferCount" => source_buffer_count,
    "PartyAudioManipulationSourceStreamGetNextBuffer" => source_next_buffer,
    "PartyAudioManipulationSourceStreamReturnBuffer" => source_return_buffer,
    "PartyAudioManipulationSinkStreamSubmitBuffer" => sink_submit_buffer,
}
