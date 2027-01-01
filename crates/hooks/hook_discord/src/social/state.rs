//! Internal state, backing structs for opaque handles, deterministic IDs, and
//! LAN message/lobby serialization for the Discord Social SDK layer.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use peerparty_core::sync::{Condvar, traced::Mutex};
use peerparty_core::{Attr, Lobby, PeerId, Permission, Value};

use crate::discord::NS;
use crate::discord::state::{KEY_USER_ID, discord_user_id, lan, lock_sdk, my_user_id};
use crate::net;

use super::abi::{
    AUDIO_MODE_VAD, ActivityInviteCb, BoolCb, CALL_STATUS_CONNECTED, CLIENT_STATUS_DISCONNECTED,
    CallOnParticipantChanged, CallOnSpeakingStatusChanged, CallOnStatusChanged,
    CallOnVoiceStateChanged, CallbackBox, DeviceChangeCb, GuildVoiceErrorCb, LogCb, ResultU64Cb,
    STATUS_ONLINE, StatusChangedCb, StringCb, U64BoolCb, U64Cb, U64StringCb, U64U64BoolCb,
    U64U64Cb, VoiceSettingsUpdatedCb, VoidCb,
};

mod data;
pub use data::{
    ActivityAssetsData, ActivityButtonData, ActivityData, ActivityInviteData, ActivityPartyData,
    ActivitySecretsData, ActivityTimestampsData, AdditionalContentData, AudioDeviceData,
    AuthCodeChallengeData, AuthCodeVerifierData, AuthorizationArgsData, CallInfoData, ChannelData,
    ClientCreateOptionsData, ClientResultData, DeviceAuthorizationArgsData, GuildChannelData,
    GuildMinimalData, GuildVoiceMemberData, GuildVoiceSnapshotData, LinkedChannelData,
    LinkedLobbyData, LobbyMemberData, MessageData, RelationshipData, SocialLobbyData,
    UserAppProfileData, UserData, UserMessageSummaryData, VadThresholdData, VoiceSettingsData,
    VoiceStateData,
};

pub const KEY_SOCIAL_SECRET: &str = "peerparty:dsoc:secret";
pub const SOCK_SOCIAL_LOBBY_MSG: &str = "dsoc:lmsg";
pub const SOCK_SOCIAL_DM: &str = "dsoc:dmsg";
const MAX_STORED_MESSAGES: usize = 256;

/// Shared state of the most recently initialized `Discord_Client`.
static ACTIVE_SOCIAL: Mutex<Option<Arc<Mutex<SocialState>>>> =
    Mutex::new("discord.social.active", None);
pub static FREE_THREADED: AtomicBool = AtomicBool::new(false);
pub(crate) static PUMP_THREAD: Mutex<Option<std::thread::JoinHandle<()>>> =
    Mutex::new("discord.social.pump_thread", None);

pub(crate) const FREE_THREADED_POLL_INTERVAL: Duration = Duration::from_millis(16);

/// Condition-variable wakeup signal for the free-threaded callback pump.
pub(crate) struct PumpWake {
    epoch: Mutex<u64>,
    cv: Condvar,
}

impl PumpWake {
    pub(crate) const fn new() -> Self {
        Self {
            epoch: Mutex::new("discord.social.wake", 0),
            cv: Condvar::new(),
        }
    }

    pub(crate) fn current(&self) -> u64 {
        *self.epoch.lock()
    }

    pub(crate) fn notify(&self) {
        let mut g = self.epoch.lock();
        *g = g.wrapping_add(1);
        drop(g);
        self.cv.notify_all();
    }

    /// Waits until `epoch != seen`, `running` becomes `false`, or `timeout` elapses.
    /// Returns `(new_seen, timed_out)`.
    pub(crate) fn wait(&self, seen: u64, running: &AtomicBool, timeout: Duration) -> (u64, bool) {
        let guard = self.epoch.lock();
        let (guard, result) = guard.wait_timeout_while(&self.cv, timeout, |g| {
            *g == seen && running.load(Ordering::Acquire)
        });
        (*guard, result.timed_out())
    }
}

pub(crate) static PUMP_WAKE: PumpWake = PumpWake::new();

pub(crate) fn notify_pump_wake() {
    PUMP_WAKE.notify();
}

pub fn set_active_social(state: Arc<Mutex<SocialState>>) {
    *ACTIVE_SOCIAL.lock() = Some(state);
    notify_pump_wake();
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
    pub local_mutes_order: VecDeque<u64>,
    pub participant_volumes: HashMap<u64, f32>,
    pub participant_volumes_order: VecDeque<u64>,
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
            local_mutes_order: VecDeque::new(),
            participant_volumes: HashMap::new(),
            participant_volumes_order: VecDeque::new(),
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
    /// Unmatched `Event::SearchDone` payloads retained briefly to close the TOCTOU window
    /// between `lan.search` and registering `pending_lobby_searches` in free-threaded mode.
    pub early_search_results: HashMap<u64, Vec<Lobby>>,
    pub pending_lobby_joins: HashMap<String, Vec<PendingLobbyOp>>,
    pub pending_lobby_joins_order: VecDeque<String>,
    /// Local lobbies queued for LAN creation/update after releasing `lock_social`.
    pub pending_lobby_creates: Vec<(SocialLobbyData, BTreeMap<String, String>)>,
    pub messages: VecDeque<MessageData>,
    pub message_seq: u64,
    /// `message_id -> join_secret` and `sender_id -> join_secret` for incoming invites.
    pub invite_secrets_by_msg: HashMap<u64, String>,
    pub invite_secrets_by_msg_order: VecDeque<u64>,
    pub invite_secrets_by_sender: HashMap<u64, String>,
    pub invite_secrets_by_sender_order: VecDeque<u64>,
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
    pub(crate) order: SocialStateOrder,
}

#[derive(Default)]
pub(crate) struct SocialStateOrder {
    pub(crate) ids: VecDeque<u64>,
    pub(crate) lobbies: VecDeque<u64>,
    pub(crate) lan_to_social_lobby: VecDeque<String>,
    pub(crate) pending_lobby_searches: VecDeque<u64>,
    pub(crate) early_search_results: VecDeque<u64>,
    pub(crate) calls: VecDeque<u64>,
}

pub(crate) const MAX_SOCIAL_IDS: usize = 512;
pub(crate) const MAX_SOCIAL_LOBBIES: usize = 256;
pub(crate) const MAX_SOCIAL_PENDING_SEARCHES: usize = 64;
pub(crate) const MAX_SOCIAL_EARLY_SEARCH_RESULTS: usize = 64;
pub(crate) const MAX_SOCIAL_CALLS: usize = 128;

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
            early_search_results: HashMap::new(),
            pending_lobby_joins: HashMap::new(),
            pending_lobby_joins_order: VecDeque::new(),
            pending_lobby_creates: Vec::new(),
            messages: VecDeque::new(),
            message_seq: 1,
            invite_secrets_by_msg: HashMap::new(),
            invite_secrets_by_msg_order: VecDeque::new(),
            invite_secrets_by_sender: HashMap::new(),
            invite_secrets_by_sender_order: VecDeque::new(),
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
            order: SocialStateOrder::default(),
        }
    }

    pub(crate) fn insert_id(&mut self, user_id: u64, peer: PeerId) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.ids,
            &mut self.order.ids,
            user_id,
            peer,
            MAX_SOCIAL_IDS,
            false,
        );
    }

    pub(crate) fn insert_lobby_map(&mut self, lan_id: String, lobby_id: u64) -> Option<String> {
        let mut evicted_lan = None;
        if !self.lan_to_social_lobby.contains_key(&lan_id) {
            while self.lan_to_social_lobby.len() >= MAX_SOCIAL_LOBBIES {
                let Some(oldest_lan) = self.order.lan_to_social_lobby.pop_front() else {
                    break;
                };
                if let Some(evicted_lid) = self.lan_to_social_lobby.remove(&oldest_lan)
                    && !self.lan_to_social_lobby.values().any(|&v| v == evicted_lid)
                {
                    self.lobbies.remove(&evicted_lid);
                    self.order.lobbies.retain(|&id| id != evicted_lid);
                }
                if !oldest_lan.is_empty() && evicted_lan.is_none() {
                    evicted_lan = Some(oldest_lan);
                }
            }
            self.order.lan_to_social_lobby.push_back(lan_id.clone());
        }
        self.lan_to_social_lobby.insert(lan_id, lobby_id);
        evicted_lan
    }

    pub(crate) fn insert_lobby(&mut self, lobby_id: u64, lobby: SocialLobbyData) -> Option<String> {
        let mut evicted_lan = None;
        if !self.lobbies.contains_key(&lobby_id) {
            while self.lobbies.len() >= MAX_SOCIAL_LOBBIES {
                let Some(oldest_id) = self.order.lobbies.pop_front() else {
                    break;
                };
                if let Some(evicted) = self.lobbies.remove(&oldest_id)
                    && !evicted.lan_id.is_empty()
                {
                    self.lan_to_social_lobby.remove(&evicted.lan_id);
                    self.order
                        .lan_to_social_lobby
                        .retain(|k| k != &evicted.lan_id);
                    if evicted_lan.is_none() {
                        evicted_lan = Some(evicted.lan_id);
                    }
                }
            }
            self.order.lobbies.push_back(lobby_id);
        }
        self.lobbies.insert(lobby_id, lobby);
        evicted_lan
    }

    /// Upserts a LAN lobby snapshot into both `lan_to_social_lobby` and `lobbies`,
    /// recording any evicted LAN IDs in `pending_evicted_lan`.
    pub(crate) fn upsert_lan_lobby(
        &mut self,
        lan_lobby: &Lobby,
        lan_ref: Option<&peerparty_core::Lan>,
        pending_evicted_lan: &mut Vec<String>,
    ) -> u64 {
        let local = SocialLobbyData::from_lan_lobby(lan_lobby, lan_ref, self.application_id);
        let lid = local.id;
        if let Some(ev) = self.insert_lobby_map(local.lan_id.clone(), lid) {
            pending_evicted_lan.push(ev);
        }
        if let Some(ev) = self.insert_lobby(lid, local) {
            pending_evicted_lan.push(ev);
        }
        lid
    }

    pub(crate) fn insert_pending_search(&mut self, search_id: u64, op: PendingLobbyOp) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.pending_lobby_searches,
            &mut self.order.pending_lobby_searches,
            search_id,
            op,
            MAX_SOCIAL_PENDING_SEARCHES,
            false,
        );
    }

    pub(crate) fn insert_early_search_result(&mut self, search_id: u64, results: Vec<Lobby>) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.early_search_results,
            &mut self.order.early_search_results,
            search_id,
            results,
            MAX_SOCIAL_EARLY_SEARCH_RESULTS,
            false,
        );
    }

    pub(crate) fn take_early_search_result(&mut self, search_id: u64) -> Option<Vec<Lobby>> {
        let results = self.early_search_results.remove(&search_id)?;
        self.order
            .early_search_results
            .retain(|&id| id != search_id);
        Some(results)
    }

    pub(crate) fn insert_call(&mut self, channel_id: u64, call: Arc<Mutex<CallInner>>) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.calls,
            &mut self.order.calls,
            channel_id,
            call,
            MAX_SOCIAL_CALLS,
            false,
        );
    }

    pub fn push_cb(&mut self, f: impl FnOnce() + Send + 'static) {
        const MAX_QUEUED_CBS: usize = 4096;
        if self.queue.len() >= MAX_QUEUED_CBS {
            self.queue.pop_front();
        }
        self.queue.push_back(Box::new(f));
        notify_pump_wake();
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
                self.insert_id(uid, peer);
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
        let found = lan_ref.find_peer(|p| social_user_id(p) == user_id)?;
        self.insert_id(user_id, found);
        Some(found)
    }

    pub fn create_local_lobby(
        &mut self,
        secret: String,
        lobby_id: u64,
        lobby_metadata: BTreeMap<String, String>,
        member_metadata: BTreeMap<String, String>,
        pending_evicted_lan: &mut Vec<String>,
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
        let local = SocialLobbyData {
            id: lobby_id,
            lan_id: format!("dsoc-{lobby_id:016x}"),
            secret,
            metadata: lobby_metadata,
            members: vec![member],
        };
        if let Some(ev) = self.insert_lobby(lobby_id, local.clone()) {
            pending_evicted_lan.push(ev);
        }
        self.pending_lobby_creates
            .push((local.clone(), member_metadata));
        local
    }
}

/// Publishes a locally created social lobby to the LAN without holding `lock_social`.
pub(super) fn publish_local_lobby(
    lan_ref: &peerparty_core::Lan,
    local: &SocialLobbyData,
    member_metadata: &BTreeMap<String, String>,
) -> Option<String> {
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
    let created = lan_ref.create_lobby(lan_lobby).ok()?;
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
    Some(created.id)
}

/// Applies published LAN lobby IDs to `st`, skipping lobbies removed while `lock_social`
/// was released and queuing their orphaned LAN IDs in `pending_evicted_lan` to leave.
pub(super) fn apply_created_lobby_maps(
    st: &mut SocialState,
    created_maps: Vec<(u64, String)>,
    pending_evicted_lan: &mut Vec<String>,
) {
    for (lid, created_id) in created_maps {
        if let Some(lobby) = st.lobbies.get_mut(&lid) {
            lobby.lan_id = created_id.clone();
        } else {
            pending_evicted_lan.push(created_id);
            continue;
        }
        if let Some(ev) = st.insert_lobby_map(created_id, lid) {
            pending_evicted_lan.push(ev);
        }
    }
    pending_evicted_lan.retain(|id| !st.lan_to_social_lobby.contains_key(id));
}

/// Publishes queued local lobbies outside `lock_social`, then updates LAN id mappings.
pub(super) fn drain_pending_lobby_creates(
    state: &Arc<Mutex<SocialState>>,
    creates: Vec<(SocialLobbyData, BTreeMap<String, String>)>,
    pending_evicted_lan: &mut Vec<String>,
) {
    if creates.is_empty() {
        return;
    }
    let Some(lan_ref) = lan() else {
        return;
    };
    let mut created_maps = Vec::new();
    for (local, member_metadata) in creates {
        if let Some(created_id) = publish_local_lobby(lan_ref, &local, &member_metadata) {
            created_maps.push((local.id, created_id));
        }
    }
    if created_maps.is_empty() {
        return;
    }
    let mut st = lock_social(state, "discord.social.lobby");
    apply_created_lobby_maps(&mut st, created_maps, pending_evicted_lan);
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
    let content_end = content.floor_char_boundary(content.len().min(65535));
    let content_bytes = content.as_bytes().get(..content_end).unwrap_or_default();
    let mut out = Vec::with_capacity(30 + content_bytes.len());
    out.extend_from_slice(&channel_id.to_le_bytes());
    out.extend_from_slice(&msg_id.to_le_bytes());
    out.extend_from_slice(&timestamp.to_le_bytes());
    out.extend_from_slice(&(content_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(content_bytes);
    let count = metadata.len().min(64) as u16;
    out.extend_from_slice(&count.to_le_bytes());
    for (k, v) in metadata.iter().take(count as usize) {
        let kb = k
            .as_bytes()
            .get(..k.floor_char_boundary(k.len().min(256)))
            .unwrap_or_default();
        let vb = v
            .as_bytes()
            .get(..v.floor_char_boundary(v.len().min(1024)))
            .unwrap_or_default();
        out.extend_from_slice(&(kb.len() as u16).to_le_bytes());
        out.extend_from_slice(kb);
        out.extend_from_slice(&(vb.len() as u16).to_le_bytes());
        out.extend_from_slice(vb);
    }
    out
}

pub type WireMessage = (u64, u64, u64, String, BTreeMap<String, String>);

pub fn decode_wire_message(data: &[u8]) -> Option<WireMessage> {
    if data.len() < 30 {
        return None;
    }
    let channel_id = u64::from_le_bytes(data.get(0..8)?.try_into().ok()?);
    let msg_id = u64::from_le_bytes(data.get(8..16)?.try_into().ok()?);
    let timestamp = u64::from_le_bytes(data.get(16..24)?.try_into().ok()?);
    let content_len = u32::from_le_bytes(data.get(24..28)?.try_into().ok()?) as usize;
    let mut pos: usize = 28;
    let content_end = pos.checked_add(content_len)?;
    let content = String::from_utf8_lossy(data.get(pos..content_end)?).into_owned();
    pos = content_end;
    let meta_count = u16::from_le_bytes(data.get(pos..pos + 2)?.try_into().ok()?) as usize;
    pos += 2;
    let mut metadata = BTreeMap::new();
    for _ in 0..meta_count.min(64) {
        let Some(kl_bytes) = data.get(pos..pos + 2).and_then(|s| s.try_into().ok()) else {
            break;
        };
        let kl = u16::from_le_bytes(kl_bytes) as usize;
        pos += 2;
        let Some(k_end) = pos.checked_add(kl) else {
            break;
        };
        let Some(k_bytes) = data.get(pos..k_end) else {
            break;
        };
        let k = String::from_utf8_lossy(k_bytes).into_owned();
        pos = k_end;
        let Some(vl_bytes) = data.get(pos..pos + 2).and_then(|s| s.try_into().ok()) else {
            break;
        };
        let vl = u16::from_le_bytes(vl_bytes) as usize;
        pos += 2;
        let Some(v_end) = pos.checked_add(vl) else {
            break;
        };
        let Some(v_bytes) = data.get(pos..v_end) else {
            break;
        };
        let v = String::from_utf8_lossy(v_bytes).into_owned();
        pos = v_end;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_created_lobby_maps_skips_removed_lobby_and_queues_orphan_leave() {
        let _g = crate::test_guard();
        let mut st = SocialState::new();
        let mut evicted = Vec::new();
        // Create lobby 100 (kept) and lobby 200 (removed before create finishes).
        st.create_local_lobby(
            "s1".into(),
            100,
            BTreeMap::new(),
            BTreeMap::new(),
            &mut evicted,
        );
        st.create_local_lobby(
            "s2".into(),
            200,
            BTreeMap::new(),
            BTreeMap::new(),
            &mut evicted,
        );
        st.lobbies.remove(&200);
        st.order.lobbies.retain(|&id| id != 200);

        apply_created_lobby_maps(
            &mut st,
            vec![
                (100, "lan-live".to_string()),
                (200, "lan-orphan".to_string()),
            ],
            &mut evicted,
        );

        // Live lobby mapping and lan_id are updated.
        assert_eq!(
            st.lobbies.get(&100).map(|l| l.lan_id.as_str()),
            Some("lan-live")
        );
        assert_eq!(st.lan_to_social_lobby.get("lan-live").copied(), Some(100));
        // Removed lobby must not gain a dangling map entry and must be queued to leave.
        assert!(!st.lan_to_social_lobby.contains_key("lan-orphan"));
        assert_eq!(evicted, vec!["lan-orphan".to_string()]);
    }
}
