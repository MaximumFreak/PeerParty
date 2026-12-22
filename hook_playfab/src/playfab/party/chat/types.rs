//! PlayFab Party chat constants and C ABI state-change structs.

pub(in crate::playfab::party) const CHAT_KEY: &str = "cc";
pub(in crate::playfab::party) const CHAT_LANGUAGE_KEY: &str = "ccl";
pub(super) const ROOM_PREFIX: &str = "party:";
pub(super) const ENTITY_TYPE: &str = "title_player_account";

// PARTY_STATE_CHANGE_TYPE
pub(super) const CREATE_CHAT_CONTROL_COMPLETED: u32 = 31;
pub(super) const DESTROY_CHAT_CONTROL_COMPLETED: u32 = 32;
pub(super) const CHAT_CONTROL_CREATED: u32 = 33;
pub(super) const CHAT_CONTROL_DESTROYED: u32 = 34;
pub(super) const SET_CHAT_AUDIO_ENCODER_BITRATE_COMPLETED: u32 = 35;
pub(super) const CHAT_TEXT_RECEIVED: u32 = 36;
pub(super) const SET_CHAT_AUDIO_INPUT_COMPLETED: u32 = 38;
pub(super) const SET_CHAT_AUDIO_OUTPUT_COMPLETED: u32 = 39;
pub(super) const LOCAL_CHAT_AUDIO_INPUT_CHANGED: u32 = 40;
pub(super) const LOCAL_CHAT_AUDIO_OUTPUT_CHANGED: u32 = 41;
pub(super) const CHAT_CONTROL_JOINED_NETWORK: u32 = 46;
pub(super) const CHAT_CONTROL_LEFT_NETWORK: u32 = 47;
pub(super) const CONNECT_CHAT_CONTROL_COMPLETED: u32 = 48;
pub(super) const DISCONNECT_CHAT_CONTROL_COMPLETED: u32 = 49;
pub(super) const POPULATE_AVAILABLE_TEXT_TO_SPEECH_PROFILES_COMPLETED: u32 = 50;
pub(super) const SET_LANGUAGE_COMPLETED: u32 = 55;
pub(super) const SET_TRANSCRIPTION_OPTIONS_COMPLETED: u32 = 56;
pub(super) const SET_TEXT_CHAT_OPTIONS_COMPLETED: u32 = 57;
pub(super) const CONFIGURE_VOICE_STREAM_COMPLETED: u32 = 58;
pub(super) const CONFIGURE_CAPTURE_STREAM_COMPLETED: u32 = 59;
pub(super) const CONFIGURE_RENDER_STREAM_COMPLETED: u32 = 60;

// PARTY_CHAT_PERMISSION_OPTIONS
pub(super) const SEND_MICROPHONE_AUDIO: u32 = 0x1;
pub(super) const RECEIVE_MICROPHONE_AUDIO: u32 = 0x4;
pub(super) const RECEIVE_TEXT: u32 = 0x10;
pub(super) const ALL_PERMISSIONS: u32 = 0x1F;

// PARTY_AUDIO_DEVICE_SELECTION_TYPE
pub(super) const SELECTION_NONE: u32 = 0;
pub(super) const SELECTION_SYSTEM_DEFAULT: u32 = 1;
pub(super) const SELECTION_MANUAL: u32 = 3;

// PARTY_AUDIO_INPUT_STATE / PARTY_AUDIO_OUTPUT_STATE (same numbers for these three)
pub(super) const DEVICE_NONE: u32 = 0;
pub(super) const DEVICE_INITIALIZED: u32 = 1;
pub(super) const DEVICE_NOT_FOUND: u32 = 2;

// PARTY_LOCAL_CHAT_CONTROL_CHAT_INDICATOR
pub(super) const LOCAL_SILENT: u32 = 0;
pub(super) const LOCAL_TALKING: u32 = 1;
pub(super) const LOCAL_INPUT_MUTED: u32 = 2;
pub(super) const LOCAL_NO_INPUT: u32 = 3;

// PARTY_CHAT_CONTROL_CHAT_INDICATOR
pub(super) const REMOTE_SILENT: u32 = 0;
pub(super) const REMOTE_TALKING: u32 = 1;
pub(super) const REMOTE_VOICE_DISABLED: u32 = 2;
pub(super) const REMOTE_MUTED: u32 = 3;

// PARTY_VOICE_CHAT_TRANSCRIPTION_OPTIONS that ask for transcriptions.
pub(super) const TRANSCRIBE: u32 = 0x1 | 0x2 | 0x4 | 0x40;

// PARTY_AUDIO_SAMPLE_TYPE
pub(super) const SAMPLE_INTEGER: u32 = 0;
pub(super) const SAMPLE_FLOAT: u32 = 1;

/// c_maxChatTextMessageLength and c_maxLanguageCodeLength.
pub(super) const MAX_TEXT: usize = 1023;
pub(super) const MAX_LANGUAGE: usize = 84;
/// Upper bounds on FFI counts/sizes to guard against corrupt callers.
pub(super) const MAX_STREAM_BUFFERS: u32 = 250;
pub(super) const MAX_TEXT_TARGETS: u32 = 1024;
pub(super) const MAX_TEXT_BUFFERS: u32 = 4096;
pub(super) const MAX_TEXT_DATA: usize = 1024 * 1024;
pub(super) const MAX_SINK_BUFFER_BYTES: u32 = 4 * 1024 * 1024;
/// Party's voice streams: 24 kHz mono, 40 ms buffers.
pub(super) const VOICE_RATE: u32 = 24_000;
pub(super) const BUFFER_SAMPLES: usize = 960;
/// Room data kind for chat text.
pub(super) const TEXT_MESSAGE: u8 = 1;

// ---- Party.h chat structs ----

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct AudioFormat {
    pub samples_per_second: u32,
    pub channel_mask: u32,
    pub channel_count: u16,
    pub bits_per_sample: u16,
    pub sample_type: u32,
    pub interleaved: u8,
}

/// PARTY_AUDIO_MANIPULATION_SOURCE/SINK_STREAM_CONFIGURATION (same layout).
#[repr(C)]
pub(super) struct StreamConfig {
    pub format: usize,
    pub max_total_ms: u32,
}

#[repr(C)]
pub(super) struct CreateChatCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub device: usize,
    pub user: usize,
    pub language: usize,
    pub async_id: usize,
    pub chat: usize,
}

#[repr(C)]
pub(super) struct DestroyChatCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub device: usize,
    pub chat: usize,
    pub async_id: usize,
}

#[repr(C)]
pub(super) struct ChatCreated {
    pub ty: u32,
    pub chat: usize,
}

#[repr(C)]
pub(super) struct ChatDestroyed {
    pub ty: u32,
    pub chat: usize,
    pub reason: u32,
    pub detail: u32,
}

#[repr(C)]
pub(super) struct SetBitrateCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub chat: usize,
    pub bitrate: u32,
    pub async_id: usize,
}

#[repr(C)]
pub(super) struct TextReceived {
    pub ty: u32,
    pub sender: usize,
    pub receiver_count: u32,
    pub receivers: usize,
    pub language: usize,
    pub text: usize,
    pub data_size: u32,
    pub data: usize,
    pub translation_count: u32,
    pub translations: usize,
    pub options: u32,
    pub original_text: usize,
    pub detail: u32,
}

/// PARTY_SET_CHAT_AUDIO_INPUT/OUTPUT_COMPLETED_STATE_CHANGE.
#[repr(C)]
pub(super) struct SetDeviceCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub chat: usize,
    pub selection: u32,
    pub context: usize,
    pub async_id: usize,
}

/// PARTY_LOCAL_CHAT_AUDIO_INPUT/OUTPUT_CHANGED_STATE_CHANGE.
#[repr(C)]
pub(super) struct DeviceChanged {
    pub ty: u32,
    pub chat: usize,
    pub state: u32,
    pub detail: u32,
}

#[repr(C)]
pub(super) struct SetLanguageCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub chat: usize,
    pub language: usize,
    pub async_id: usize,
}

/// PARTY_SET_TRANSCRIPTION_OPTIONS / SET_TEXT_CHAT_OPTIONS_COMPLETED_STATE_CHANGE.
#[repr(C)]
pub(super) struct SetOptionsCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub chat: usize,
    pub options: u32,
    pub async_id: usize,
}

#[repr(C)]
pub(super) struct ChatJoinedNetwork {
    pub ty: u32,
    pub network: usize,
    pub chat: usize,
}

#[repr(C)]
pub(super) struct ChatLeftNetwork {
    pub ty: u32,
    pub reason: u32,
    pub detail: u32,
    pub network: usize,
    pub chat: usize,
}

/// PARTY_CONNECT / DISCONNECT_CHAT_CONTROL_COMPLETED_STATE_CHANGE.
#[repr(C)]
pub(super) struct ConnectChatCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub network: usize,
    pub chat: usize,
    pub async_id: usize,
}

/// PARTY_POPULATE_AVAILABLE_TEXT_TO_SPEECH_PROFILES_COMPLETED_STATE_CHANGE.
#[repr(C)]
pub(super) struct ChatAsyncCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub chat: usize,
    pub async_id: usize,
}

/// PARTY_CONFIGURE_AUDIO_MANIPULATION_*_STREAM_COMPLETED_STATE_CHANGE.
#[repr(C)]
pub(super) struct ConfigureStreamCompleted {
    pub ty: u32,
    pub result: u32,
    pub detail: u32,
    pub chat: usize,
    pub config: usize,
    pub async_id: usize,
}
