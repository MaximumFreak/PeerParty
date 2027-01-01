//! Internal state, ID derivation, versioned activity/relationship conversion,
//! and local storage helpers for the Discord Game SDK layer.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use peerparty_core::Lan;
use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use super::abi::{
    DISCORD_ACTIVITY_TYPE_PLAYING, DISCORD_RELATIONSHIP_FRIEND, DISCORD_STATUS_ONLINE,
    DISCORD_VERSION_3, DiscordActivityAssets, DiscordActivityPartyV2, DiscordActivityPartyV3,
    DiscordActivitySecrets, DiscordActivityTimestamps, DiscordActivityV2, DiscordActivityV3,
    DiscordClientId, DiscordInputMode, DiscordLobbyId, DiscordNetworkPeerId, DiscordPartySize,
    DiscordPresenceV2, DiscordPresenceV3, DiscordRelationshipV2, DiscordRelationshipV3,
    DiscordUser, DiscordUserId, IDiscordAchievementManager, IDiscordActivityEvents,
    IDiscordActivityManager, IDiscordApplicationManager, IDiscordCore, IDiscordImageManager,
    IDiscordLobbyEvents, IDiscordLobbyManager, IDiscordNetworkEvents, IDiscordNetworkManager,
    IDiscordOverlayEvents, IDiscordOverlayManager, IDiscordRelationshipEvents,
    IDiscordRelationshipManager, IDiscordStorageManager, IDiscordStoreManager, IDiscordUserEvents,
    IDiscordUserManager, IDiscordVoiceManager,
};
use crate::net;

mod lobby;
pub use lobby::{
    LobbyMemberTransactionObj, LobbySearchQueryObj, LobbyTransactionObj, LocalLobby, MetaOp,
    PendingJoin, PendingSearch, SearchFilter, SearchSort, lobby_matches_filters,
    parse_activity_secret, sort_search_results,
};

/// LAN lobby namespace used by Discord Game SDK lobbies.
pub const NS: &str = "discord.lobby";
/// LAN socket name carrying Discord lobby chat messages.
pub const SOCK_LOBBY_CHAT: &str = "discord:chat";
/// LAN socket name carrying Discord lobby network packets.
pub const SOCK_LOBBY_NET: &str = "discord:lnet";
/// LAN socket name carrying Discord peer-to-peer network packets.
pub const SOCK_NET: &str = "discord:net";

/// Prefix for Discord-scoped keys in LAN presence metadata.
pub const PRESENCE_PREFIX: &str = "peerparty:discord:";
/// Presence key storing a player's Discord user ID.
pub const KEY_USER_ID: &str = "peerparty:discord:uid";
/// Lobby attribute key storing the Discord lobby secret.
pub const KEY_LOBBY_SECRET: &str = "peerparty:discord:secret";
/// Lobby attribute key storing whether the Discord lobby is locked.
pub const KEY_LOBBY_LOCKED: &str = "peerparty:discord:locked";
/// Lobby attribute key storing the Discord lobby ID.
pub const KEY_LOBBY_ID: &str = "peerparty:discord:lid";
/// Prefix marking internal PeerParty presence/attribute keys hidden from the game.
pub const HIDDEN_PREFIX: &str = "peerparty:";

/// Shared state of the most recently created live `CoreObject`.
/// Held as an `Arc` so concurrent readers (`my_connect`, `takes_joins`, `overlay_changed`)
/// can never use-after-free when `core_destroy` frees `CoreObject`.
static ACTIVE_STATE: Mutex<Option<Arc<Mutex<State>>>> = Mutex::new("discord.active", None);
/// Cached overlay visibility mirrored from `overlay_changed`.
pub static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(false);

/// Stores the shared state of the most recently created live `CoreObject`.
pub fn set_active_state(state: Arc<Mutex<State>>) {
    *ACTIVE_STATE.lock() = Some(state);
}

pub fn clear_active_state_if(state: &Arc<Mutex<State>>) -> bool {
    let mut slot = ACTIVE_STATE.lock();
    if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, state)) {
        *slot = None;
        true
    } else {
        false
    }
}

pub fn active_state() -> Option<Arc<Mutex<State>>> {
    ACTIVE_STATE.lock().clone()
}

pub fn lan() -> Option<&'static Lan> {
    net::lan()
}

pub use crate::sys::lock_order::lock_sdk;

pub fn read_cstr(ptr: *const c_char) -> String {
    crate::sys::read::cstr(ptr as usize).unwrap_or_default()
}

pub fn read_fixed_cstr(buf: &[c_char]) -> String {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    if len <= 256 {
        let mut tmp = [0u8; 256];
        let mut written = 0usize;
        for (dst, &src) in tmp.iter_mut().zip(buf.iter().take(len)) {
            *dst = src as u8;
            written += 1;
        }
        String::from_utf8_lossy(tmp.get(..written).unwrap_or_default()).into_owned()
    } else {
        let bytes: Vec<u8> = buf.iter().take(len).map(|&b| b as u8).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

pub fn write_fixed_cstr(dst: &mut [c_char], text: &str) {
    dst.fill(0);
    let Some(max_bytes) = dst.len().checked_sub(1) else {
        return;
    };
    let bytes = crate::sys::ffi::truncate_utf8(text, max_bytes).as_bytes();
    for (slot, &b) in dst.iter_mut().take(bytes.len()).zip(bytes.iter()) {
        *slot = b as c_char;
    }
}

pub fn copy_cstr_out(dst: *mut c_char, cap: usize, text: &str) {
    // SAFETY: `copy_cstr` validates `dst` for null and writes at most `cap` bytes including NUL.
    unsafe { crate::sys::ffi::copy_cstr(dst.cast::<u8>(), cap, text) };
}

// ---- Deterministic IDs ----

pub fn discord_user_id(peer: PeerId) -> DiscordUserId {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&peer.0[..8]);
    let v = (u64::from_le_bytes(raw) & 0x3FFF_FFFF_FFFF_FFFF) | 0x0100_0000_0000_0000;
    v as DiscordUserId
}

pub fn network_peer_id(peer: PeerId) -> DiscordNetworkPeerId {
    discord_user_id(peer) as u64
}

pub fn my_user_id() -> DiscordUserId {
    lan().map_or(0x0100_0000_0000_0001, |l| discord_user_id(l.me()))
}

pub fn my_username() -> String {
    lan()
        .map(|l| l.name().to_string())
        .unwrap_or_else(|| "Player".into())
}

pub fn my_route_data() -> String {
    match lan() {
        Some(l) => format!("peerparty:{}", l.me().hex()),
        None => "peerparty:local".into(),
    }
}

pub fn discord_lobby_id(lan_id: &str) -> DiscordLobbyId {
    if let Ok(n) = lan_id.parse::<i64>()
        && n > 0
    {
        return n;
    }
    let mut h = peerparty_core::hash::Fnv1a64::new();
    h.write_bytes(lan_id.as_bytes());
    let v = (h.finish_u64() & 0x3FFF_FFFF_FFFF_FFFF) | 0x0200_0000_0000_0000;
    v as DiscordLobbyId
}

pub fn generate_lobby_id(seq: u64) -> DiscordLobbyId {
    let mut h = peerparty_core::hash::Fnv1a64::new();
    h.write_bytes(&my_user_id().to_le_bytes());
    h.write_bytes(&std::process::id().to_le_bytes());
    h.write_bytes(
        &std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64)
            .to_le_bytes(),
    );
    h.write_bytes(&seq.to_le_bytes());
    let v = (h.finish_u64() & 0x3FFF_FFFF_FFFF_FFFF) | 0x0200_0000_0000_0000;
    v as DiscordLobbyId
}

pub fn generate_lobby_secret(_lobby_id: DiscordLobbyId) -> String {
    let bytes: [u8; 8] = peerparty_core::crypto::random_array();
    format!("pp{:016x}", u64::from_le_bytes(bytes))
}

pub fn make_user(id: DiscordUserId, name: &str) -> DiscordUser {
    let mut u = DiscordUser {
        id,
        bot: false,
        ..Default::default()
    };
    write_fixed_cstr(&mut u.username, name);
    write_fixed_cstr(&mut u.discriminator, "0000");
    u
}

pub fn peer_of_user(st: &mut State, user_id: DiscordUserId) -> Option<PeerId> {
    let lan = lan()?;
    if user_id == discord_user_id(lan.me()) {
        return Some(lan.me());
    }
    if let Some(p) = st.ids.get(&user_id).copied() {
        return Some(p);
    }
    let found = lan.find_peer(|p| discord_user_id(p) == user_id)?;
    st.insert_id(user_id, found);
    Some(found)
}

fn parse_route_peer_id(route_data: &str) -> Option<PeerId> {
    let hex = route_data.strip_prefix("peerparty:")?;
    if hex.len() != 32 {
        return None;
    }
    PeerId::from_hex(hex)
}

fn resolve_route_peer(
    route_data: &str,
    me: PeerId,
    has_peer: impl FnOnce(PeerId) -> bool,
) -> Option<PeerId> {
    let target = parse_route_peer_id(route_data)?;
    if me == target {
        return Some(me);
    }
    has_peer(target).then_some(target)
}

pub fn peer_from_route(route_data: &str) -> Option<PeerId> {
    let lan = lan()?;
    resolve_route_peer(route_data, lan.me(), |target| {
        lan.peer_name(target).is_some()
    })
}

// ---- Version-neutral Activity & Relationship ----

#[derive(Clone, Debug, Default)]
pub struct ActivityData {
    pub r#type: i32,
    pub application_id: i64,
    pub name: String,
    pub state: String,
    pub details: String,
    pub start: i64,
    pub end: i64,
    pub large_image: String,
    pub large_text: String,
    pub small_image: String,
    pub small_text: String,
    pub party_id: String,
    pub party_current: i32,
    pub party_max: i32,
    pub party_privacy: i32,
    pub secret_match: String,
    pub secret_join: String,
    pub secret_spectate: String,
    pub instance: bool,
    pub supported_platforms: u32,
}

impl ActivityData {
    /// # Safety
    ///
    /// When non-null, `ptr` must point to a valid, properly aligned
    /// `DiscordActivityV3` (if `version >= DISCORD_VERSION_3`) or `DiscordActivityV2`.
    pub unsafe fn from_ptr(ptr: *const c_void, version: i32) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        macro_rules! from_abi {
            ($ty:ty, $privacy:expr, $platforms:expr) => {{
                // SAFETY: Caller guarantees `ptr` is a valid `$ty` for this SDK version.
                let a = unsafe { &*ptr.cast::<$ty>() };
                Some(Self {
                    r#type: a.r#type,
                    application_id: a.application_id,
                    name: read_fixed_cstr(&a.name),
                    state: read_fixed_cstr(&a.state),
                    details: read_fixed_cstr(&a.details),
                    start: a.timestamps.start,
                    end: a.timestamps.end,
                    large_image: read_fixed_cstr(&a.assets.large_image),
                    large_text: read_fixed_cstr(&a.assets.large_text),
                    small_image: read_fixed_cstr(&a.assets.small_image),
                    small_text: read_fixed_cstr(&a.assets.small_text),
                    party_id: read_fixed_cstr(&a.party.id),
                    party_current: a.party.size.current_size,
                    party_max: a.party.size.max_size,
                    party_privacy: $privacy(a),
                    secret_match: read_fixed_cstr(&a.secrets.r#match),
                    secret_join: read_fixed_cstr(&a.secrets.join),
                    secret_spectate: read_fixed_cstr(&a.secrets.spectate),
                    instance: a.instance,
                    supported_platforms: $platforms(a),
                })
            }};
        }
        if version >= DISCORD_VERSION_3 {
            from_abi!(
                DiscordActivityV3,
                |a: &DiscordActivityV3| a.party.privacy,
                |a: &DiscordActivityV3| a.supported_platforms
            )
        } else {
            from_abi!(
                DiscordActivityV2,
                |_: &DiscordActivityV2| 0,
                |_: &DiscordActivityV2| 1
            )
        }
    }

    fn app_id_or(&self, default_app_id: i64) -> i64 {
        if self.application_id != 0 {
            self.application_id
        } else {
            default_app_id
        }
    }

    fn write_common_fields(
        &self,
        name: &mut [c_char],
        state: &mut [c_char],
        details: &mut [c_char],
        assets: &mut DiscordActivityAssets,
        party_id: &mut [c_char],
        secrets: &mut DiscordActivitySecrets,
    ) {
        write_fixed_cstr(name, &self.name);
        write_fixed_cstr(state, &self.state);
        write_fixed_cstr(details, &self.details);
        write_fixed_cstr(&mut assets.large_image, &self.large_image);
        write_fixed_cstr(&mut assets.large_text, &self.large_text);
        write_fixed_cstr(&mut assets.small_image, &self.small_image);
        write_fixed_cstr(&mut assets.small_text, &self.small_text);
        write_fixed_cstr(party_id, &self.party_id);
        write_fixed_cstr(&mut secrets.r#match, &self.secret_match);
        write_fixed_cstr(&mut secrets.join, &self.secret_join);
        write_fixed_cstr(&mut secrets.spectate, &self.secret_spectate);
    }

    pub fn to_v2(&self, default_app_id: i64) -> DiscordActivityV2 {
        let mut out = DiscordActivityV2 {
            r#type: self.r#type,
            application_id: self.app_id_or(default_app_id),
            timestamps: DiscordActivityTimestamps {
                start: self.start,
                end: self.end,
            },
            assets: DiscordActivityAssets::default(),
            party: DiscordActivityPartyV2 {
                id: [0; 128],
                size: DiscordPartySize {
                    current_size: self.party_current,
                    max_size: self.party_max,
                },
            },
            secrets: DiscordActivitySecrets::default(),
            instance: self.instance,
            ..Default::default()
        };
        self.write_common_fields(
            &mut out.name,
            &mut out.state,
            &mut out.details,
            &mut out.assets,
            &mut out.party.id,
            &mut out.secrets,
        );
        out
    }

    pub fn to_v3(&self, default_app_id: i64) -> DiscordActivityV3 {
        let mut out = DiscordActivityV3 {
            r#type: self.r#type,
            application_id: self.app_id_or(default_app_id),
            timestamps: DiscordActivityTimestamps {
                start: self.start,
                end: self.end,
            },
            assets: DiscordActivityAssets::default(),
            party: DiscordActivityPartyV3 {
                id: [0; 128],
                size: DiscordPartySize {
                    current_size: self.party_current,
                    max_size: self.party_max,
                },
                privacy: self.party_privacy,
            },
            secrets: DiscordActivitySecrets::default(),
            instance: self.instance,
            supported_platforms: if self.supported_platforms != 0 {
                self.supported_platforms
            } else {
                1
            },
            ..Default::default()
        };
        self.write_common_fields(
            &mut out.name,
            &mut out.state,
            &mut out.details,
            &mut out.assets,
            &mut out.party.id,
            &mut out.secrets,
        );
        out
    }

    pub fn to_presence_kv(&self) -> Vec<(String, String)> {
        let mut kv = Vec::new();
        let push = |kv: &mut Vec<(String, String)>, k: &str, v: &str| {
            if !v.is_empty() {
                kv.push((format!("{PRESENCE_PREFIX}{k}"), v.to_string()));
            }
        };
        push(&mut kv, "state", &self.state);
        push(&mut kv, "details", &self.details);
        push(&mut kv, "party_id", &self.party_id);
        if self.party_current > 0 || self.party_max > 0 {
            kv.push((
                format!("{PRESENCE_PREFIX}party_cur"),
                self.party_current.to_string(),
            ));
            kv.push((
                format!("{PRESENCE_PREFIX}party_max"),
                self.party_max.to_string(),
            ));
        }
        push(&mut kv, "join", &self.secret_join);
        push(&mut kv, "spectate", &self.secret_spectate);
        push(&mut kv, "match", &self.secret_match);
        kv
    }

    pub fn from_presence_kv(kv: &[(String, String)], default_app_id: i64) -> Self {
        let mut a = Self {
            r#type: DISCORD_ACTIVITY_TYPE_PLAYING,
            application_id: default_app_id,
            supported_platforms: 1,
            ..Default::default()
        };
        for (k, v) in kv {
            let Some(rest) = k.strip_prefix(PRESENCE_PREFIX) else {
                continue;
            };
            match rest {
                "state" => a.state = v.clone(),
                "details" => a.details = v.clone(),
                "party_id" => a.party_id = v.clone(),
                "party_cur" => a.party_current = v.parse().unwrap_or(0),
                "party_max" => a.party_max = v.parse().unwrap_or(0),
                "join" => a.secret_join = v.clone(),
                "spectate" => a.secret_spectate = v.clone(),
                "match" => a.secret_match = v.clone(),
                _ => {}
            }
        }
        a
    }
}

#[derive(Clone, Debug)]
pub struct RelationshipData {
    pub user_id: DiscordUserId,
    pub username: String,
    pub status: i32,
    pub r#type: i32,
    pub activity: ActivityData,
}

impl RelationshipData {
    pub fn to_v2(&self, default_app_id: i64) -> DiscordRelationshipV2 {
        DiscordRelationshipV2 {
            r#type: self.r#type,
            user: make_user(self.user_id, &self.username),
            presence: DiscordPresenceV2 {
                status: self.status,
                activity: self.activity.to_v2(default_app_id),
            },
        }
    }

    pub fn to_v3(&self, default_app_id: i64) -> DiscordRelationshipV3 {
        DiscordRelationshipV3 {
            r#type: self.r#type,
            user: make_user(self.user_id, &self.username),
            presence: DiscordPresenceV3 {
                status: self.status,
                activity: self.activity.to_v3(default_app_id),
            },
        }
    }

    /// # Safety
    ///
    /// When non-null, `out` must be writable and properly aligned for
    /// `DiscordRelationshipV3` (if `version >= DISCORD_VERSION_3`) or `DiscordRelationshipV2`.
    pub unsafe fn write_to(&self, out: *mut c_void, version: i32, default_app_id: i64) {
        if out.is_null() {
            return;
        }
        if version >= DISCORD_VERSION_3 {
            // SAFETY: Caller guarantees `out` is writable for `DiscordRelationshipV3`.
            unsafe { *out.cast::<DiscordRelationshipV3>() = self.to_v3(default_app_id) };
        } else {
            // SAFETY: Caller guarantees `out` is writable for `DiscordRelationshipV2`.
            unsafe { *out.cast::<DiscordRelationshipV2>() = self.to_v2(default_app_id) };
        }
    }
}

// ---- Manager Wrapper Objects ----

#[repr(C)]
pub struct AppManagerObj {
    pub vtable: IDiscordApplicationManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct UserManagerObj {
    pub vtable: IDiscordUserManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct ImageManagerObj {
    pub vtable: IDiscordImageManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct ActivityManagerObj {
    pub vtable: IDiscordActivityManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct RelationshipManagerObj {
    pub vtable: IDiscordRelationshipManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct LobbyManagerObj {
    pub vtable: IDiscordLobbyManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct NetworkManagerObj {
    pub vtable: IDiscordNetworkManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct OverlayManagerObj {
    pub vtable: IDiscordOverlayManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct StorageManagerObj {
    pub vtable: IDiscordStorageManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct StoreManagerObj {
    pub vtable: IDiscordStoreManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct VoiceManagerObj {
    pub vtable: IDiscordVoiceManager,
    pub core: *mut CoreObject,
}

#[repr(C)]
pub struct AchievementManagerObj {
    pub vtable: IDiscordAchievementManager,
    pub core: *mut CoreObject,
}

#[derive(Default)]
pub(crate) struct StateOrder {
    pub(crate) pending_invites: VecDeque<DiscordUserId>,
    pub(crate) lobbies: VecDeque<DiscordLobbyId>,
    pub(crate) lan_to_discord_lobby: VecDeque<String>,
    pub(crate) pending_joins: VecDeque<String>,
    pub(crate) pending_searches: VecDeque<u64>,
    pub(crate) lobby_network_connected: VecDeque<DiscordLobbyId>,
    pub(crate) lobby_channels: VecDeque<(DiscordLobbyId, u8)>,
    pub(crate) net_peers: VecDeque<DiscordNetworkPeerId>,
    pub(crate) net_channels: VecDeque<(DiscordNetworkPeerId, u8)>,
    pub(crate) voice_local_mute: VecDeque<i64>,
    pub(crate) voice_local_volume: VecDeque<i64>,
    pub(crate) ids: VecDeque<DiscordUserId>,
    pub(crate) achievements: VecDeque<i64>,
}

// ---- Core State & Object ----

pub struct State {
    pub version: i32,
    pub client_id: DiscordClientId,
    pub event_data: usize,
    pub user_events: Option<IDiscordUserEvents>,
    pub user_events_ptr: usize,
    pub activity_events: Option<IDiscordActivityEvents>,
    pub activity_events_ptr: usize,
    pub relationship_events: Option<IDiscordRelationshipEvents>,
    pub relationship_events_ptr: usize,
    pub lobby_events: Option<IDiscordLobbyEvents>,
    pub lobby_events_ptr: usize,
    pub network_events: Option<IDiscordNetworkEvents>,
    pub network_events_ptr: usize,
    pub overlay_events: Option<IDiscordOverlayEvents>,
    pub overlay_events_ptr: usize,
    pub bootstrapped: bool,
    pub queue: VecDeque<Box<dyn FnOnce() + Send>>,
    pub activity: Option<ActivityData>,
    pub pending_invites: HashMap<DiscordUserId, String>,
    pub relationships: Vec<RelationshipData>,
    pub filtered_relationships: Vec<RelationshipData>,
    pub lobbies: HashMap<DiscordLobbyId, LocalLobby>,
    pub lan_to_discord_lobby: HashMap<String, DiscordLobbyId>,
    pub lobby_seq: u64,
    pub pending_joins: HashMap<String, Vec<PendingJoin>>,
    pub pending_searches: HashMap<u64, PendingSearch>,
    pub search_results: Vec<DiscordLobbyId>,
    pub lobby_network_connected: HashSet<DiscordLobbyId>,
    pub lobby_channels: HashMap<(DiscordLobbyId, u8), bool>,
    pub net_peers: HashMap<DiscordNetworkPeerId, Option<PeerId>>,
    pub net_channels: HashMap<(DiscordNetworkPeerId, u8), bool>,
    pub ids: HashMap<DiscordUserId, PeerId>,
    pub voice_input_mode: DiscordInputMode,
    pub voice_self_mute: bool,
    pub voice_self_deaf: bool,
    pub voice_local_mute: HashMap<i64, bool>,
    pub voice_local_volume: HashMap<i64, u8>,
    pub achievements: BTreeMap<i64, (u8, String)>,
    pub storage_dir_override: Option<PathBuf>,
    pub(crate) order: StateOrder,
}

impl State {
    pub fn new(version: i32, client_id: DiscordClientId) -> Self {
        Self {
            version,
            client_id,
            event_data: 0,
            user_events: None,
            user_events_ptr: 0,
            activity_events: None,
            activity_events_ptr: 0,
            relationship_events: None,
            relationship_events_ptr: 0,
            lobby_events: None,
            lobby_events_ptr: 0,
            network_events: None,
            network_events_ptr: 0,
            overlay_events: None,
            overlay_events_ptr: 0,
            bootstrapped: false,
            queue: VecDeque::new(),
            activity: None,
            pending_invites: HashMap::new(),
            relationships: Vec::new(),
            filtered_relationships: Vec::new(),
            lobbies: HashMap::new(),
            lan_to_discord_lobby: HashMap::new(),
            lobby_seq: 1,
            pending_joins: HashMap::new(),
            pending_searches: HashMap::new(),
            search_results: Vec::new(),
            lobby_network_connected: HashSet::new(),
            lobby_channels: HashMap::new(),
            net_peers: HashMap::new(),
            net_channels: HashMap::new(),
            ids: HashMap::new(),
            voice_input_mode: DiscordInputMode::default(),
            voice_self_mute: false,
            voice_self_deaf: false,
            voice_local_mute: HashMap::new(),
            voice_local_volume: HashMap::new(),
            achievements: BTreeMap::new(),
            storage_dir_override: None,
            order: StateOrder::default(),
        }
    }

    pub fn push_cb(&mut self, f: impl FnOnce() + Send + 'static) {
        const MAX_QUEUED_CBS: usize = 4096;
        if self.queue.len() >= MAX_QUEUED_CBS {
            self.queue.pop_front();
        }
        self.queue.push_back(Box::new(f));
    }

    pub(crate) fn read_events<T: SanitizeEvents>(ptr: usize) -> Option<T> {
        if ptr == 0 || !crate::sys::read::readable(ptr, std::mem::size_of::<T>()) {
            return None;
        }
        // SAFETY: `ptr` is non-null and verified readable for `size_of::<T>()` bytes;
        // `read_unaligned` handles any caller alignment safely.
        let raw = unsafe { std::ptr::read_unaligned(ptr as *const T) };
        Some(raw.sanitize())
    }

    pub(crate) fn resolve_events<T: SanitizeEvents>(cached: Option<T>, ptr: usize) -> Option<T> {
        cached.or_else(|| Self::read_events(ptr))
    }

    pub fn user_events(&self) -> Option<IDiscordUserEvents> {
        Self::resolve_events(self.user_events, self.user_events_ptr)
    }

    pub fn activity_events(&self) -> Option<IDiscordActivityEvents> {
        Self::resolve_events(self.activity_events, self.activity_events_ptr)
    }

    pub fn relationship_events(&self) -> Option<IDiscordRelationshipEvents> {
        Self::resolve_events(self.relationship_events, self.relationship_events_ptr)
    }

    pub fn lobby_events(&self) -> Option<IDiscordLobbyEvents> {
        Self::resolve_events(self.lobby_events, self.lobby_events_ptr)
    }

    pub fn network_events(&self) -> Option<IDiscordNetworkEvents> {
        Self::resolve_events(self.network_events, self.network_events_ptr)
    }

    pub fn publish_presence(&self) {
        let mut kv = Vec::new();
        kv.push((KEY_USER_ID.into(), my_user_id().to_string()));
        if let Some(act) = &self.activity {
            kv.extend(act.to_presence_kv());
        }
        net::set_presence("discord", kv);
    }

    pub fn refresh_relationships(&mut self) {
        let mut rels = Vec::new();
        if let Some(lan) = lan() {
            let mut peers = lan.peers();
            peers.sort_by_key(|(id, _)| *id);
            for (peer, name) in peers {
                let uid = discord_user_id(peer);
                self.insert_id(uid, peer);
                let kv = lan.presence(peer);
                let act = ActivityData::from_presence_kv(&kv, self.client_id);
                rels.push(RelationshipData {
                    user_id: uid,
                    username: name,
                    status: DISCORD_STATUS_ONLINE,
                    r#type: DISCORD_RELATIONSHIP_FRIEND,
                    activity: act,
                });
            }
        }
        self.filtered_relationships.clone_from(&rels);
        self.relationships = rels;
    }

    pub fn storage_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.storage_dir_override {
            return Some(dir.clone());
        }
        let base = crate::util::local_store::game_dir("discord")?;
        let sub = lan()
            .map(|l| l.me().hex())
            .unwrap_or_else(|| "local".into());
        Some(base.join(sub))
    }
}

/// Filters out non-executable garbage pointers in raw caller event tables.
/// Managed wrappers allocate event tables with uninitialized heap memory (e.g.
/// `AllocHGlobal`) and only populate each manager's table once that manager is
/// initialized, so uninitialized slots can contain heap or unmapped addresses.
pub(crate) trait SanitizeEvents: Copy {
    fn sanitize(self) -> Self;
}

#[inline]
fn exec_slot<F: Copy>(slot: Option<F>, addr: impl FnOnce(F) -> usize) -> Option<F> {
    slot.filter(|&f| crate::sys::win::executable(addr(f)))
}

impl SanitizeEvents for IDiscordUserEvents {
    fn sanitize(self) -> Self {
        Self {
            on_current_user_update: exec_slot(self.on_current_user_update, |f| f as usize),
        }
    }
}

impl SanitizeEvents for IDiscordActivityEvents {
    fn sanitize(self) -> Self {
        Self {
            on_activity_join: exec_slot(self.on_activity_join, |f| f as usize),
            on_activity_spectate: exec_slot(self.on_activity_spectate, |f| f as usize),
            on_activity_join_request: exec_slot(self.on_activity_join_request, |f| f as usize),
            on_activity_invite: exec_slot(self.on_activity_invite, |f| f as usize),
        }
    }
}

impl SanitizeEvents for IDiscordRelationshipEvents {
    fn sanitize(self) -> Self {
        Self {
            on_refresh: exec_slot(self.on_refresh, |f| f as usize),
            on_relationship_update: exec_slot(self.on_relationship_update, |f| f as usize),
        }
    }
}

impl SanitizeEvents for IDiscordLobbyEvents {
    fn sanitize(self) -> Self {
        Self {
            on_lobby_update: exec_slot(self.on_lobby_update, |f| f as usize),
            on_lobby_delete: exec_slot(self.on_lobby_delete, |f| f as usize),
            on_member_connect: exec_slot(self.on_member_connect, |f| f as usize),
            on_member_update: exec_slot(self.on_member_update, |f| f as usize),
            on_member_disconnect: exec_slot(self.on_member_disconnect, |f| f as usize),
            on_lobby_message: exec_slot(self.on_lobby_message, |f| f as usize),
            on_speaking: exec_slot(self.on_speaking, |f| f as usize),
            on_network_message: exec_slot(self.on_network_message, |f| f as usize),
        }
    }
}

impl SanitizeEvents for IDiscordNetworkEvents {
    fn sanitize(self) -> Self {
        Self {
            on_message: exec_slot(self.on_message, |f| f as usize),
            on_route_update: exec_slot(self.on_route_update, |f| f as usize),
        }
    }
}

impl SanitizeEvents for IDiscordOverlayEvents {
    fn sanitize(self) -> Self {
        Self {
            on_toggle: exec_slot(self.on_toggle, |f| f as usize),
        }
    }
}

/// The root `IDiscordCore` object handed back to the game from `DiscordCreate`.
/// `vtable` MUST remain the first field so `*mut IDiscordCore` casts cleanly to `*mut CoreObject`.
#[repr(C)]
pub struct CoreObject {
    pub vtable: IDiscordCore,
    pub state: Arc<Mutex<State>>,
    pub app: AppManagerObj,
    pub user: UserManagerObj,
    pub image: ImageManagerObj,
    pub activity: ActivityManagerObj,
    pub relationship: RelationshipManagerObj,
    pub lobby: LobbyManagerObj,
    pub network: NetworkManagerObj,
    pub overlay: OverlayManagerObj,
    pub storage: StorageManagerObj,
    pub store: StoreManagerObj,
    pub voice: VoiceManagerObj,
    pub achievement: AchievementManagerObj,
}

#[cfg(test)]
mod route_tests {
    use super::*;

    #[test]
    fn resolve_route_peer_matches_me_peers_and_rejects_bad_inputs() {
        let me = PeerId::random();
        let peer_a = PeerId::random();
        let peer_b = PeerId::random();
        let unknown = PeerId::random();
        let peers = [peer_a, peer_b];

        let me_hex = me.hex();
        let peer_a_hex = peer_a.hex();
        let peer_b_upper = peer_b.hex().to_ascii_uppercase();
        let peer_a_mixed: String = peer_a_hex
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();

        // Me match does not need to consult peers.
        let mut called = false;
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{me_hex}"), me, |p| {
                called = true;
                peers.contains(&p)
            }),
            Some(me)
        );
        assert!(!called);

        // Peer match: lowercase, mixed-case, and uppercase hex.
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{peer_a_hex}"), me, |p| peers
                .contains(&p)),
            Some(peer_a)
        );
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{peer_a_mixed}"), me, |p| peers
                .contains(&p)),
            Some(peer_a)
        );
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{peer_b_upper}"), me, |p| peers
                .contains(&p)),
            Some(peer_b)
        );

        // Unknown peer, wrong prefix, wrong length, and whitespace-padded hex are rejected.
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{}", unknown.hex()), me, |p| {
                peers.contains(&p)
            }),
            None
        );
        assert_eq!(
            resolve_route_peer(&peer_a_hex, me, |p| peers.contains(&p)),
            None
        );
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{}", &peer_a_hex[..31]), me, |p| {
                peers.contains(&p)
            }),
            None
        );
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{peer_a_hex}00"), me, |p| {
                peers.contains(&p)
            }),
            None
        );
        assert_eq!(
            resolve_route_peer(&format!("peerparty: {peer_a_hex}"), me, |p| {
                peers.contains(&p)
            }),
            None
        );
        assert_eq!(
            resolve_route_peer(&format!("peerparty:{peer_a_hex} "), me, |p| {
                peers.contains(&p)
            }),
            None
        );
    }
}
