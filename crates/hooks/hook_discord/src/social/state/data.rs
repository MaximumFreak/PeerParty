//! Backing Rust structs for opaque Discord Social SDK handles.

use std::collections::{BTreeMap, HashMap};

use peerparty_core::{Attr, Lan, Lobby, Value};

use crate::discord::state::{HIDDEN_PREFIX, KEY_LOBBY_ID, PRESENCE_PREFIX, my_username};

use super::super::abi::{
    ACTIVITY_ACTION_JOIN, ACTIVITY_PARTY_PRIVACY_PUBLIC, ACTIVITY_TYPE_PLAYING,
    AUTH_CHALLENGE_S256, ERROR_TYPE_NONE, ERROR_TYPE_VALIDATION_ERROR, HTTP_STATUS_OK,
    RELATIONSHIP_FRIEND, RELATIONSHIP_NONE, STATUS_ONLINE, VOICE_INPUT_MODE_VAD,
};
use super::{KEY_SOCIAL_SECRET, my_social_user_id, social_lobby_id, social_user_id};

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
