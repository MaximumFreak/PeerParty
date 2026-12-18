//! Internal state, backing structs for opaque handles, deterministic IDs, and
//! LAN message/lobby serialization for the Discord Social SDK layer.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lan, Lobby, PeerId, Permission, Value};

use crate::discord::NS;
use crate::discord::state::{
    HIDDEN_PREFIX, KEY_LOBBY_ID, KEY_USER_ID, PRESENCE_PREFIX, discord_user_id, lan, lock_sdk,
    my_user_id, my_username,
};
use crate::net;

use super::abi::{
    ACTIVITY_ACTION_JOIN, ACTIVITY_PARTY_PRIVACY_PUBLIC, ACTIVITY_TYPE_PLAYING, AUDIO_MODE_VAD,
    AUTH_CHALLENGE_S256, ActivityInviteCb, BoolCb, CALL_STATUS_CONNECTED,
    CLIENT_STATUS_DISCONNECTED, CallOnParticipantChanged, CallOnSpeakingStatusChanged,
    CallOnStatusChanged, CallOnVoiceStateChanged, CallbackBox, DeviceChangeCb, ERROR_TYPE_NONE,
    ERROR_TYPE_VALIDATION_ERROR, GuildVoiceErrorCb, HTTP_STATUS_OK, LogCb, RELATIONSHIP_FRIEND,
    RELATIONSHIP_NONE, ResultU64Cb, STATUS_ONLINE, StatusChangedCb, StringCb, U64BoolCb, U64Cb,
    U64StringCb, U64U64BoolCb, U64U64Cb, VOICE_INPUT_MODE_VAD, VoiceSettingsUpdatedCb, VoidCb,
};

pub const KEY_SOCIAL_SECRET: &str = "peerparty:dsoc:secret";
pub const SOCK_SOCIAL_LOBBY_MSG: &str = "dsoc:lmsg";
pub const SOCK_SOCIAL_DM: &str = "dsoc:dmsg";
const MAX_STORED_MESSAGES: usize = 256;

/// Shared state of the most recently initialized `Discord_Client`.
static ACTIVE_SOCIAL: Mutex<Option<Arc<Mutex<SocialState>>>> =
    Mutex::new("discord.social.active", None);
pub static FREE_THREADED: AtomicBool = AtomicBool::new(false);

pub fn set_active_social(state: Arc<Mutex<SocialState>>) {
    *ACTIVE_SOCIAL.lock() = Some(state);
}

pub fn clear_active_social_if(state: &Arc<Mutex<SocialState>>) -> bool {
    let mut slot = ACTIVE_SOCIAL.lock();
    if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, state)) {
        *slot = None;
        true
    } else {
        false
    }
}

pub fn active_social() -> Option<Arc<Mutex<SocialState>>> {
    ACTIVE_SOCIAL.lock().clone()
}

pub fn social_user_id(peer: PeerId) -> u64 {
    discord_user_id(peer) as u64
}

pub fn my_social_user_id() -> u64 {
    my_user_id() as u64
}

/// Deterministic positive 64-bit lobby ID from a Social SDK lobby secret string.
pub fn social_lobby_id(secret: &str) -> u64 {
    let mut h = peerparty_core::hash::Fnv1a64::new();
    h.write_bytes(b"dsoc:lobby:");
    h.write_bytes(secret.as_bytes());
    (h.finish_u64() & 0x3FFF_FFFF_FFFF_FFFF) | 0x0300_0000_0000_0000
}

/// Deterministic symmetric DM channel ID for two users.
pub fn dm_channel_id(a: u64, b: u64) -> u64 {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut h = peerparty_core::hash::Fnv1a64::new();
    h.write_bytes(b"dsoc:dm:");
    h.write_bytes(&lo.to_le_bytes());
    h.write_bytes(&hi.to_le_bytes());
    (h.finish_u64() & 0x3FFF_FFFF_FFFF_FFFF) | 0x0400_0000_0000_0000
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

// ---- Backing Rust structs for opaque handles ----

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityAssetsData {
    pub large_image: Option<String>,
    pub large_text: Option<String>,
    pub large_url: Option<String>,
    pub small_image: Option<String>,
    pub small_text: Option<String>,
    pub small_url: Option<String>,
    pub invite_cover_image: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityTimestampsData {
    pub start: u64,
    pub end: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityPartyData {
    pub id: String,
    pub current_size: i32,
    pub max_size: i32,
    pub privacy: i32,
}

impl Default for ActivityPartyData {
    fn default() -> Self {
        Self {
            id: String::new(),
            current_size: 0,
            max_size: 0,
            privacy: ACTIVITY_PARTY_PRIVACY_PUBLIC,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivitySecretsData {
    pub join: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityButtonData {
    pub label: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityData {
    pub name: String,
    pub r#type: i32,
    pub status_display_type: Option<i32>,
    pub state: Option<String>,
    pub state_url: Option<String>,
    pub details: Option<String>,
    pub details_url: Option<String>,
    pub application_id: Option<u64>,
    pub parent_application_id: Option<u64>,
    pub assets: Option<ActivityAssetsData>,
    pub timestamps: Option<ActivityTimestampsData>,
    pub party: Option<ActivityPartyData>,
    pub secrets: Option<ActivitySecretsData>,
    pub supported_platforms: i32,
    pub buttons: Vec<ActivityButtonData>,
}

impl Default for ActivityData {
    fn default() -> Self {
        Self {
            name: String::new(),
            r#type: ACTIVITY_TYPE_PLAYING,
            status_display_type: None,
            state: None,
            state_url: None,
            details: None,
            details_url: None,
            application_id: None,
            parent_application_id: None,
            assets: None,
            timestamps: None,
            party: None,
            secrets: None,
            supported_platforms: 1,
            buttons: Vec::new(),
        }
    }
}

impl ActivityData {
    pub fn to_presence_kv(&self) -> Vec<(String, String)> {
        let mut kv = Vec::new();
        let push = |kv: &mut Vec<(String, String)>, k: &str, v: &str| {
            if !v.is_empty() {
                kv.push((format!("{PRESENCE_PREFIX}{k}"), v.to_string()));
            }
        };
        if let Some(s) = &self.state {
            push(&mut kv, "state", s);
        }
        if let Some(d) = &self.details {
            push(&mut kv, "details", d);
        }
        if let Some(p) = &self.party {
            push(&mut kv, "party_id", &p.id);
            if p.current_size > 0 || p.max_size > 0 {
                kv.push((
                    format!("{PRESENCE_PREFIX}party_cur"),
                    p.current_size.to_string(),
                ));
                kv.push((
                    format!("{PRESENCE_PREFIX}party_max"),
                    p.max_size.to_string(),
                ));
            }
        }
        if let Some(s) = &self.secrets {
            push(&mut kv, "join", &s.join);
        }
        kv
    }

    pub fn from_presence_kv(kv: &[(String, String)], default_app_id: u64) -> Option<Self> {
        let mut a = Self {
            application_id: (default_app_id != 0).then_some(default_app_id),
            ..Default::default()
        };
        let mut any = false;
        let mut party_id = String::new();
        let mut party_cur = 0i32;
        let mut party_max = 0i32;
        let mut secret_join = String::new();
        for (k, v) in kv {
            let Some(rest) = k.strip_prefix(PRESENCE_PREFIX) else {
                continue;
            };
            match rest {
                "state" => {
                    a.state = Some(v.clone());
                    any = true;
                }
                "details" => {
                    a.details = Some(v.clone());
                    any = true;
                }
                "party_id" => {
                    party_id = v.clone();
                    any = true;
                }
                "party_cur" => {
                    party_cur = v.parse().unwrap_or(0);
                    any = true;
                }
                "party_max" => {
                    party_max = v.parse().unwrap_or(0);
                    any = true;
                }
                "join" => {
                    secret_join = v.clone();
                    any = true;
                }
                _ => {}
            }
        }
        if !any {
            return None;
        }
        if !party_id.is_empty() || party_cur > 0 || party_max > 0 {
            a.party = Some(ActivityPartyData {
                id: party_id,
                current_size: party_cur,
                max_size: party_max,
                privacy: ACTIVITY_PARTY_PRIVACY_PUBLIC,
            });
        }
        if !secret_join.is_empty() {
            a.secrets = Some(ActivitySecretsData { join: secret_join });
        }
        Some(a)
    }
}

#[derive(Clone, Debug)]
pub struct ActivityInviteData {
    pub sender_id: u64,
    pub channel_id: u64,
    pub message_id: u64,
    pub r#type: i32,
    pub application_id: u64,
    pub parent_application_id: u64,
    pub party_id: String,
    pub session_id: String,
    pub is_valid: bool,
}

impl Default for ActivityInviteData {
    fn default() -> Self {
        Self {
            sender_id: 0,
            channel_id: 0,
            message_id: 0,
            r#type: ACTIVITY_ACTION_JOIN,
            application_id: 0,
            parent_application_id: 0,
            party_id: String::new(),
            session_id: String::new(),
            is_valid: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClientResultData {
    pub error_type: i32,
    pub error: String,
    pub error_code: i32,
    pub status: i32,
    pub response_body: String,
    pub successful: bool,
    pub retryable: bool,
    pub retry_after: f32,
}

impl ClientResultData {
    pub fn ok() -> Self {
        Self {
            error_type: ERROR_TYPE_NONE,
            error: String::new(),
            error_code: 0,
            status: HTTP_STATUS_OK,
            response_body: String::new(),
            successful: true,
            retryable: false,
            retry_after: 0.0,
        }
    }

    pub fn err(error_type: i32, status: i32, msg: impl Into<String>) -> Self {
        Self {
            error_type,
            error: msg.into(),
            error_code: error_type,
            status,
            response_body: String::new(),
            successful: false,
            retryable: false,
            retry_after: 0.0,
        }
    }

    pub fn validation(msg: impl Into<String>) -> Self {
        Self::err(ERROR_TYPE_VALIDATION_ERROR, 400, msg)
    }
}

#[derive(Clone, Debug)]
pub struct AuthCodeChallengeData {
    pub method: i32,
    pub challenge: String,
}

impl Default for AuthCodeChallengeData {
    fn default() -> Self {
        Self {
            method: AUTH_CHALLENGE_S256,
            challenge: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AuthCodeVerifierData {
    pub challenge: AuthCodeChallengeData,
    pub verifier: String,
}

#[derive(Clone, Debug, Default)]
pub struct AuthorizationArgsData {
    pub client_id: u64,
    pub scopes: String,
    pub state: Option<String>,
    pub nonce: Option<String>,
    pub code_challenge: Option<AuthCodeChallengeData>,
    pub integration_type: Option<i32>,
    pub custom_scheme_param: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceAuthorizationArgsData {
    pub client_id: u64,
    pub scopes: String,
}

#[derive(Clone, Debug, Default)]
pub struct ClientCreateOptionsData {
    pub web_base: String,
    pub api_base: String,
    pub experimental_audio_system: i32,
    pub android_prevent_comms: bool,
    pub cpu_affinity_mask: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct VoiceStateData {
    pub self_deaf: bool,
    pub self_mute: bool,
}

#[derive(Clone, Debug)]
pub struct VadThresholdData {
    pub threshold: f32,
    pub automatic: bool,
}

impl Default for VadThresholdData {
    fn default() -> Self {
        Self {
            threshold: -60.0,
            automatic: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDeviceData {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

impl AudioDeviceData {
    pub fn default_device() -> Self {
        Self {
            id: "default".into(),
            name: "Default".into(),
            is_default: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct VoiceSettingsData {
    pub self_mute: bool,
    pub self_deaf: bool,
    pub input_mode: i32,
    pub ptt_key: String,
    pub input_volume: f32,
    pub output_volume: f32,
    pub agc: bool,
    pub echo_cancellation: bool,
    pub noise_suppression: bool,
    pub noise_cancellation: bool,
}

impl Default for VoiceSettingsData {
    fn default() -> Self {
        Self {
            self_mute: false,
            self_deaf: false,
            input_mode: VOICE_INPUT_MODE_VAD,
            ptt_key: String::new(),
            input_volume: 100.0,
            output_volume: 100.0,
            agc: true,
            echo_cancellation: true,
            noise_suppression: true,
            noise_cancellation: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChannelData {
    pub id: u64,
    pub name: String,
    pub recipients: Vec<u64>,
    pub r#type: i32,
}

#[derive(Clone, Debug, Default)]
pub struct GuildMinimalData {
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct LinkedLobbyData {
    pub application_id: u64,
    pub lobby_id: u64,
}

#[derive(Clone, Debug, Default)]
pub struct LinkedChannelData {
    pub id: u64,
    pub name: String,
    pub guild_id: u64,
}

#[derive(Clone, Debug, Default)]
pub struct GuildChannelData {
    pub id: u64,
    pub name: String,
    pub r#type: i32,
    pub position: i32,
    pub parent_id: Option<u64>,
    pub is_linkable: bool,
    pub is_viewable_and_writeable: bool,
    pub linked_lobby: Option<LinkedLobbyData>,
}

#[derive(Clone, Debug, Default)]
pub struct UserAppProfileData {
    pub avatar_hash: String,
    pub metadata: String,
    pub provider_id: Option<String>,
    pub provider_issued_user_id: String,
    pub provider_type: i32,
    pub username: String,
}

#[derive(Clone, Debug)]
pub struct RelationshipData {
    pub id: u64,
    pub discord_type: i32,
    pub game_type: i32,
    pub is_spam_request: bool,
    pub user: Option<Box<UserData>>,
}

impl Default for RelationshipData {
    fn default() -> Self {
        Self {
            id: 0,
            discord_type: RELATIONSHIP_NONE,
            game_type: RELATIONSHIP_NONE,
            is_spam_request: false,
            user: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct UserData {
    pub id: u64,
    pub username: String,
    pub display_name: String,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
    pub is_provisional: bool,
    pub status: i32,
    pub activity: Option<ActivityData>,
    pub is_friend: bool,
}

impl UserData {
    pub fn local(
        display_override: Option<&str>,
        status: i32,
        activity: Option<ActivityData>,
    ) -> Self {
        let username = my_username();
        let display = display_override
            .filter(|s| !s.is_empty())
            .unwrap_or(&username)
            .to_string();
        Self {
            id: my_social_user_id(),
            username,
            display_name: display.clone(),
            global_name: Some(display),
            avatar: None,
            is_provisional: false,
            status,
            activity,
            is_friend: false,
        }
    }

    pub fn peer(id: u64, name: &str, activity: Option<ActivityData>) -> Self {
        Self {
            id,
            username: name.to_string(),
            display_name: name.to_string(),
            global_name: Some(name.to_string()),
            avatar: None,
            is_provisional: false,
            status: STATUS_ONLINE,
            activity,
            is_friend: true,
        }
    }

    pub fn relationship(&self) -> RelationshipData {
        let rtype = if self.is_friend {
            RELATIONSHIP_FRIEND
        } else {
            RELATIONSHIP_NONE
        };
        RelationshipData {
            id: self.id,
            discord_type: rtype,
            game_type: rtype,
            is_spam_request: false,
            user: Some(Box::new(self.clone())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct LobbyMemberData {
    pub id: u64,
    pub connected: bool,
    pub can_link_lobby: bool,
    pub metadata: BTreeMap<String, String>,
    pub user: Option<UserData>,
}

#[derive(Clone, Debug)]
pub struct SocialLobbyData {
    pub id: u64,
    pub lan_id: String,
    pub secret: String,
    pub metadata: BTreeMap<String, String>,
    pub members: Vec<LobbyMemberData>,
}

impl SocialLobbyData {
    pub fn from_lan_lobby(lobby: &Lobby, lan_ref: Option<&Lan>, app_id: u64) -> Self {
        let mut metadata = BTreeMap::new();
        let mut secret = String::new();
        let mut lid = 0u64;
        for a in &lobby.attrs {
            if a.key == KEY_SOCIAL_SECRET {
                if let Value::Str(s) = &a.value {
                    secret = s.clone();
                }
            } else if a.key == KEY_LOBBY_ID {
                if let Value::Str(s) = &a.value
                    && let Ok(parsed) = s.parse::<u64>()
                    && parsed > 0
                {
                    lid = parsed;
                }
            } else if !a.key.starts_with(HIDDEN_PREFIX) {
                metadata.insert(a.key.clone(), value_to_string(&a.value));
            }
        }
        if lid == 0 {
            lid = if !secret.is_empty() {
                social_lobby_id(&secret)
            } else {
                social_lobby_id(&lobby.id)
            };
        }
        let mut members = Vec::with_capacity(lobby.members.len());
        for m in &lobby.members {
            let uid = social_user_id(m.id);
            let name = lan_ref
                .and_then(|l| {
                    if l.me() == m.id {
                        Some(l.name().to_string())
                    } else {
                        l.peer_name(m.id)
                    }
                })
                .unwrap_or_else(|| "Player".into());
            let act = lan_ref.and_then(|l| {
                if l.me() == m.id {
                    None
                } else {
                    ActivityData::from_presence_kv(&l.presence(m.id), app_id)
                }
            });
            let mut mm = BTreeMap::new();
            for a in &m.attrs {
                if !a.key.starts_with(HIDDEN_PREFIX) {
                    mm.insert(a.key.clone(), value_to_string(&a.value));
                }
            }
            let user = if lan_ref.is_some_and(|l| l.me() == m.id) {
                UserData::local(Some(&name), STATUS_ONLINE, act)
            } else {
                UserData::peer(uid, &name, act)
            };
            members.push(LobbyMemberData {
                id: uid,
                connected: true,
                can_link_lobby: false,
                metadata: mm,
                user: Some(user),
            });
        }
        Self {
            id: lid,
            lan_id: lobby.id.clone(),
            secret,
            metadata,
            members,
        }
    }

    pub fn build_lan_attrs(&self) -> Vec<Attr> {
        let mut attrs = Vec::with_capacity(self.metadata.len() + 2);
        attrs.push(Attr {
            key: KEY_LOBBY_ID.into(),
            value: Value::Str(self.id.to_string()),
            public: true,
        });
        attrs.push(Attr {
            key: KEY_SOCIAL_SECRET.into(),
            value: Value::Str(self.secret.clone()),
            public: true,
        });
        for (k, v) in &self.metadata {
            attrs.push(Attr {
                key: k.clone(),
                value: Value::Str(v.clone()),
                public: true,
            });
        }
        attrs
    }
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::Str(s) => s.clone(),
        Value::Int(i) => i.to_string(),
        Value::Double(f) => f.to_string(),
        Value::Bool(b) => b.to_string(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdditionalContentData {
    pub r#type: i32,
    pub title: Option<String>,
    pub count: u8,
}

#[derive(Clone, Debug)]
pub struct MessageData {
    pub id: u64,
    pub channel_id: u64,
    pub lobby_id: Option<u64>,
    pub author_id: u64,
    pub recipient_id: u64,
    pub application_id: Option<u64>,
    pub content: String,
    pub metadata: BTreeMap<String, String>,
    pub sent_timestamp: u64,
    pub edited_timestamp: u64,
    pub sent_from_game: bool,
    pub author: Option<UserData>,
    pub recipient: Option<UserData>,
    pub lobby: Option<SocialLobbyData>,
}

#[derive(Clone, Debug, Default)]
pub struct UserMessageSummaryData {
    pub user_id: u64,
    pub last_message_id: u64,
}

#[derive(Clone, Debug, Default)]
pub struct GuildVoiceMemberData {
    pub user_id: u64,
    pub display_name: String,
    pub username: String,
    pub avatar_hash: Option<String>,
    pub mute: bool,
    pub deaf: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub speaking: i32,
}

#[derive(Clone, Debug, Default)]
pub struct GuildVoiceSnapshotData {
    pub members: Vec<GuildVoiceMemberData>,
    pub channel: GuildChannelData,
    pub selected: bool,
    pub speaking_available: bool,
}

#[derive(Clone, Debug)]
pub struct CallInfoData {
    pub channel_id: u64,
    pub guild_id: u64,
    pub participants: Vec<u64>,
    pub voice_states: HashMap<u64, VoiceStateData>,
}

pub struct CallInner {
    pub channel_id: u64,
    pub guild_id: u64,
    pub status: i32,
    pub audio_mode: i32,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub ptt_active: bool,
    pub ptt_release_delay: u32,
    pub vad_automatic: bool,
    pub vad_threshold: f32,
    pub participants: Vec<u64>,
    pub local_mutes: HashMap<u64, bool>,
    pub participant_volumes: HashMap<u64, f32>,
    pub on_voice_state: Option<CallbackBox<CallOnVoiceStateChanged>>,
    pub on_participant: Option<CallbackBox<CallOnParticipantChanged>>,
    pub on_speaking: Option<CallbackBox<CallOnSpeakingStatusChanged>>,
    pub on_status: Option<CallbackBox<CallOnStatusChanged>>,
}

impl CallInner {
    pub fn new(channel_id: u64, participants: Vec<u64>) -> Self {
        Self {
            channel_id,
            guild_id: 0,
            status: CALL_STATUS_CONNECTED,
            audio_mode: AUDIO_MODE_VAD,
            self_mute: false,
            self_deaf: false,
            ptt_active: false,
            ptt_release_delay: 20,
            vad_automatic: true,
            vad_threshold: -60.0,
            participants,
            local_mutes: HashMap::new(),
            participant_volumes: HashMap::new(),
            on_voice_state: None,
            on_participant: None,
            on_speaking: None,
            on_status: None,
        }
    }

    pub fn to_info(&self) -> CallInfoData {
        let mut voice_states = HashMap::new();
        for &uid in &self.participants {
            voice_states.insert(
                uid,
                VoiceStateData {
                    self_deaf: uid == my_social_user_id() && self.self_deaf,
                    self_mute: uid == my_social_user_id() && self.self_mute,
                },
            );
        }
        CallInfoData {
            channel_id: self.channel_id,
            guild_id: self.guild_id,
            participants: self.participants.clone(),
            voice_states,
        }
    }
}

/// Shared handle behind `Discord_Call::opaque[0]`.
#[derive(Clone)]
pub struct CallHandleData(pub Arc<Mutex<CallInner>>);

// ---- Pending async lobby join/create ----

pub struct PendingLobbyOp {
    pub secret: String,
    pub lobby_id: u64,
    pub lobby_metadata: BTreeMap<String, String>,
    pub member_metadata: BTreeMap<String, String>,
    pub callback: CallbackBox<ResultU64Cb>,
}

// ---- Main Client State ----

pub struct SocialState {
    pub application_id: u64,
    pub status: i32,
    pub authenticated: bool,
    pub online_status: i32,
    pub provisional_display_name: Option<String>,
    pub activity: Option<ActivityData>,
    pub queue: VecDeque<Box<dyn FnOnce() + Send>>,
    pub ids: HashMap<u64, PeerId>,
    pub relationships: Vec<UserData>,
    pub lobbies: HashMap<u64, SocialLobbyData>,
    pub lan_to_social_lobby: HashMap<String, u64>,
    pub pending_lobby_searches: HashMap<u64, PendingLobbyOp>,
    pub pending_lobby_joins: HashMap<String, Vec<PendingLobbyOp>>,
    pub messages: VecDeque<MessageData>,
    pub message_seq: u64,
    /// `message_id -> join_secret` and `sender_id -> join_secret` for incoming invites.
    pub invite_secrets_by_msg: HashMap<u64, String>,
    pub invite_secrets_by_sender: HashMap<u64, String>,
    pub calls: HashMap<u64, Arc<Mutex<CallInner>>>,
    pub voice_settings: VoiceSettingsData,
    pub current_input_device: String,
    pub current_output_device: String,

    // Persistent client callbacks (RAII freed on overwrite or client drop)
    pub on_status_changed: Option<Arc<CallbackBox<StatusChangedCb>>>,
    pub on_lobby_created: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_lobby_deleted: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_lobby_updated: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_lobby_member_added: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_lobby_member_removed: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_lobby_member_updated: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_message_created: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_message_deleted: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_message_updated: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_activity_invite_created: Option<Arc<CallbackBox<ActivityInviteCb>>>,
    pub on_activity_invite_updated: Option<Arc<CallbackBox<ActivityInviteCb>>>,
    pub on_activity_join: Option<Arc<CallbackBox<StringCb>>>,
    pub on_activity_join_with_app: Option<Arc<CallbackBox<U64StringCb>>>,
    pub on_relationship_created: Option<Arc<CallbackBox<U64BoolCb>>>,
    pub on_relationship_deleted: Option<Arc<CallbackBox<U64BoolCb>>>,
    pub on_relationship_groups_updated: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_user_updated: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_device_change: Option<Arc<CallbackBox<DeviceChangeCb>>>,
    pub on_no_audio_input: Option<Arc<CallbackBox<BoolCb>>>,
    pub on_voice_participant_changed: Option<Arc<CallbackBox<U64U64BoolCb>>>,
    pub on_voice_settings_updated: Option<Arc<CallbackBox<VoiceSettingsUpdatedCb>>>,
    pub on_token_expiration: Option<Arc<CallbackBox<VoidCb>>>,
    pub on_authorize_request: Option<Arc<CallbackBox<VoidCb>>>,
    pub on_authorize_device_closed: Option<Arc<CallbackBox<VoidCb>>>,
    pub on_log: Vec<Arc<CallbackBox<LogCb>>>,
    pub on_guild_voice_error: Option<Arc<CallbackBox<GuildVoiceErrorCb>>>,
    pub on_guild_voice_member_added: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_guild_voice_member_removed: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_guild_voice_member_updated: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_guild_voice_speaking_started: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_guild_voice_speaking_stopped: Option<Arc<CallbackBox<U64U64Cb>>>,
    pub on_guild_voice_channel_selected: Option<Arc<CallbackBox<U64Cb>>>,
    pub on_guild_voice_conn_status: Option<Arc<CallbackBox<StringCb>>>,
}

impl SocialState {
    pub fn new() -> Self {
        Self {
            application_id: 0,
            status: CLIENT_STATUS_DISCONNECTED,
            authenticated: false,
            online_status: STATUS_ONLINE,
            provisional_display_name: None,
            activity: None,
            queue: VecDeque::new(),
            ids: HashMap::new(),
            relationships: Vec::new(),
            lobbies: HashMap::new(),
            lan_to_social_lobby: HashMap::new(),
            pending_lobby_searches: HashMap::new(),
            pending_lobby_joins: HashMap::new(),
            messages: VecDeque::new(),
            message_seq: 1,
            invite_secrets_by_msg: HashMap::new(),
            invite_secrets_by_sender: HashMap::new(),
            calls: HashMap::new(),
            voice_settings: VoiceSettingsData::default(),
            current_input_device: "default".into(),
            current_output_device: "default".into(),
            on_status_changed: None,
            on_lobby_created: None,
            on_lobby_deleted: None,
            on_lobby_updated: None,
            on_lobby_member_added: None,
            on_lobby_member_removed: None,
            on_lobby_member_updated: None,
            on_message_created: None,
            on_message_deleted: None,
            on_message_updated: None,
            on_activity_invite_created: None,
            on_activity_invite_updated: None,
            on_activity_join: None,
            on_activity_join_with_app: None,
            on_relationship_created: None,
            on_relationship_deleted: None,
            on_relationship_groups_updated: None,
            on_user_updated: None,
            on_device_change: None,
            on_no_audio_input: None,
            on_voice_participant_changed: None,
            on_voice_settings_updated: None,
            on_token_expiration: None,
            on_authorize_request: None,
            on_authorize_device_closed: None,
            on_log: Vec::new(),
            on_guild_voice_error: None,
            on_guild_voice_member_added: None,
            on_guild_voice_member_removed: None,
            on_guild_voice_member_updated: None,
            on_guild_voice_speaking_started: None,
            on_guild_voice_speaking_stopped: None,
            on_guild_voice_channel_selected: None,
            on_guild_voice_conn_status: None,
        }
    }

    pub fn push_cb(&mut self, f: impl FnOnce() + Send + 'static) {
        self.queue.push_back(Box::new(f));
    }

    pub fn next_message_id(&mut self) -> u64 {
        let seq = self.message_seq;
        self.message_seq = self.message_seq.wrapping_add(1).max(1);
        let ts = now_unix_ms() << 16;
        let low = (my_social_user_id() ^ seq) & 0xFFFF;
        (ts | low).max(1)
    }

    pub fn store_message(&mut self, msg: MessageData) {
        if self.messages.len() >= MAX_STORED_MESSAGES {
            self.messages.pop_front();
        }
        self.messages.push_back(msg);
    }

    pub fn current_user(&self) -> UserData {
        UserData::local(
            self.provisional_display_name.as_deref(),
            self.online_status,
            self.activity.clone(),
        )
    }

    pub fn find_user(&self, user_id: u64) -> Option<UserData> {
        if user_id == my_social_user_id() {
            return Some(self.current_user());
        }
        if let Some(u) = self.relationships.iter().find(|u| u.id == user_id) {
            return Some(u.clone());
        }
        for lobby in self.lobbies.values() {
            if let Some(m) = lobby.members.iter().find(|m| m.id == user_id)
                && let Some(u) = &m.user
            {
                return Some(u.clone());
            }
        }
        None
    }

    pub fn publish_presence(&self) {
        let mut kv = Vec::new();
        kv.push((KEY_USER_ID.into(), my_social_user_id().to_string()));
        if let Some(act) = &self.activity {
            kv.extend(act.to_presence_kv());
        }
        net::set_presence("discord", kv);
    }

    pub fn refresh_relationships(&mut self) {
        let mut rels = Vec::new();
        if let Some(lan_ref) = lan() {
            let mut peers = lan_ref.peers();
            peers.sort_by_key(|(id, _)| *id);
            for (peer, name) in peers {
                let uid = social_user_id(peer);
                self.ids.insert(uid, peer);
                let kv = lan_ref.presence(peer);
                let act = ActivityData::from_presence_kv(&kv, self.application_id);
                rels.push(UserData::peer(uid, &name, act));
            }
        }
        self.relationships = rels;
    }

    pub fn peer_of_user(&mut self, user_id: u64) -> Option<PeerId> {
        let lan_ref = lan()?;
        if user_id == social_user_id(lan_ref.me()) {
            return Some(lan_ref.me());
        }
        if let Some(p) = self.ids.get(&user_id).copied() {
            return Some(p);
        }
        let found = lan_ref
            .peers()
            .into_iter()
            .map(|(p, _)| p)
            .find(|&p| social_user_id(p) == user_id)?;
        self.ids.insert(user_id, found);
        Some(found)
    }

    pub fn create_local_lobby(
        &mut self,
        secret: String,
        lobby_id: u64,
        lobby_metadata: BTreeMap<String, String>,
        member_metadata: BTreeMap<String, String>,
    ) -> SocialLobbyData {
        let me = self.current_user();
        let me_id = me.id;
        let member = LobbyMemberData {
            id: me_id,
            connected: true,
            can_link_lobby: false,
            metadata: member_metadata.clone(),
            user: Some(me),
        };
        let mut local = SocialLobbyData {
            id: lobby_id,
            lan_id: format!("dsoc-{lobby_id:016x}"),
            secret,
            metadata: lobby_metadata,
            members: vec![member],
        };
        if let Some(lan_ref) = lan() {
            let attrs = local.build_lan_attrs();
            let lan_lobby = Lobby {
                id: local.lan_id.clone(),
                namespace: NS.into(),
                owner: lan_ref.me(),
                bucket: String::new(),
                max_members: 64,
                permission: Permission::Public,
                allow_invites: true,
                host_migration: true,
                join_by_id: true,
                attrs,
                members: Vec::new(),
                claim: Default::default(),
            };
            if let Ok(created) = lan_ref.create_lobby(lan_lobby) {
                local.lan_id = created.id.clone();
                if !member_metadata.is_empty() {
                    let mattrs: Vec<Attr> = member_metadata
                        .iter()
                        .map(|(k, v)| Attr {
                            key: k.clone(),
                            value: Value::Str(v.clone()),
                            public: true,
                        })
                        .collect();
                    let _ = lan_ref.update(&created.id, None, &mattrs, &[]);
                }
                self.lan_to_social_lobby.insert(created.id, lobby_id);
            }
        }
        self.lobbies.insert(lobby_id, local.clone());
        local
    }
}

/// Wire encoding for Social SDK lobby/DM messages over LAN sockets.
/// Format: `[channel_or_lobby_id: u64][msg_id: u64][timestamp: u64][content_len: u32][content][meta_count: u16][k_len: u16][k][v_len: u16][v]...`
pub fn encode_wire_message(
    channel_id: u64,
    msg_id: u64,
    timestamp: u64,
    content: &str,
    metadata: &BTreeMap<String, String>,
) -> Vec<u8> {
    let content_bytes = content.as_bytes();
    let mut out = Vec::with_capacity(30 + content_bytes.len());
    out.extend_from_slice(&channel_id.to_le_bytes());
    out.extend_from_slice(&msg_id.to_le_bytes());
    out.extend_from_slice(&timestamp.to_le_bytes());
    out.extend_from_slice(&(content_bytes.len().min(65535) as u32).to_le_bytes());
    out.extend_from_slice(&content_bytes[..content_bytes.len().min(65535)]);
    let count = metadata.len().min(64) as u16;
    out.extend_from_slice(&count.to_le_bytes());
    for (k, v) in metadata.iter().take(count as usize) {
        let kb = &k.as_bytes()[..k.len().min(256)];
        let vb = &v.as_bytes()[..v.len().min(1024)];
        out.extend_from_slice(&(kb.len() as u16).to_le_bytes());
        out.extend_from_slice(kb);
        out.extend_from_slice(&(vb.len() as u16).to_le_bytes());
        out.extend_from_slice(vb);
    }
    out
}

pub fn decode_wire_message(
    data: &[u8],
) -> Option<(u64, u64, u64, String, BTreeMap<String, String>)> {
    if data.len() < 30 {
        return None;
    }
    let channel_id = u64::from_le_bytes(data[0..8].try_into().ok()?);
    let msg_id = u64::from_le_bytes(data[8..16].try_into().ok()?);
    let timestamp = u64::from_le_bytes(data[16..24].try_into().ok()?);
    let content_len = u32::from_le_bytes(data[24..28].try_into().ok()?) as usize;
    let mut pos: usize = 28;
    if pos.checked_add(content_len)? > data.len() {
        return None;
    }
    let content = String::from_utf8_lossy(&data[pos..pos + content_len]).into_owned();
    pos += content_len;
    if pos + 2 > data.len() {
        return None;
    }
    let meta_count = u16::from_le_bytes(data[pos..pos + 2].try_into().ok()?) as usize;
    pos += 2;
    let mut metadata = BTreeMap::new();
    for _ in 0..meta_count.min(64) {
        if pos + 2 > data.len() {
            break;
        }
        let kl = u16::from_le_bytes(data[pos..pos + 2].try_into().ok()?) as usize;
        pos += 2;
        if pos.checked_add(kl).is_none_or(|e| e > data.len()) {
            break;
        }
        let k = String::from_utf8_lossy(&data[pos..pos + kl]).into_owned();
        pos += kl;
        if pos + 2 > data.len() {
            break;
        }
        let vl = u16::from_le_bytes(data[pos..pos + 2].try_into().ok()?) as usize;
        pos += 2;
        if pos.checked_add(vl).is_none_or(|e| e > data.len()) {
            break;
        }
        let v = String::from_utf8_lossy(&data[pos..pos + vl]).into_owned();
        pos += vl;
        metadata.insert(k, v);
    }
    Some((channel_id, msg_id, timestamp, content, metadata))
}

/// Wrapper stored in `Discord_Client::opaque`.
pub struct ClientHandle(pub Arc<Mutex<SocialState>>);

pub fn lock_social<'a>(
    state: &'a Arc<Mutex<SocialState>>,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<peerparty_core::sync::traced::MutexGuard<'a, SocialState>>
{
    lock_sdk(state, name)
}
