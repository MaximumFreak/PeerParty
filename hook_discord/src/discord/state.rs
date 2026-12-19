//! Internal state, ID derivation, versioned activity/relationship conversion,
//! lobby transaction/search types, and local storage helpers for the Discord Game SDK layer.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lan, Lobby, PeerId, Permission, Value};

use super::abi::{
    DISCORD_ACTIVITY_TYPE_PLAYING, DISCORD_LOBBY_TYPE_PRIVATE, DISCORD_LOBBY_TYPE_PUBLIC,
    DISCORD_RELATIONSHIP_FRIEND, DISCORD_SEARCH_CAST_NUMBER, DISCORD_SEARCH_CMP_EQ,
    DISCORD_SEARCH_CMP_GE, DISCORD_SEARCH_CMP_GT, DISCORD_SEARCH_CMP_LE, DISCORD_SEARCH_CMP_LT,
    DISCORD_SEARCH_CMP_NE, DISCORD_STATUS_ONLINE, DISCORD_VERSION_3, DiscordActivityAssets,
    DiscordActivityPartyV2, DiscordActivityPartyV3, DiscordActivitySecrets,
    DiscordActivityTimestamps, DiscordActivityV2, DiscordActivityV3, DiscordClientId,
    DiscordInputMode, DiscordLobby, DiscordLobbyId, DiscordNetworkPeerId, DiscordPartySize,
    DiscordPresenceV2, DiscordPresenceV3, DiscordRelationshipV2, DiscordRelationshipV3,
    DiscordUser, DiscordUserId, IDiscordAchievementEvents, IDiscordAchievementManager,
    IDiscordActivityEvents, IDiscordActivityManager, IDiscordApplicationManager, IDiscordCore,
    IDiscordImageManager, IDiscordLobbyEvents, IDiscordLobbyManager,
    IDiscordLobbyMemberTransaction, IDiscordLobbySearchQuery, IDiscordLobbyTransaction,
    IDiscordNetworkEvents, IDiscordNetworkManager, IDiscordOverlayEvents, IDiscordOverlayManager,
    IDiscordRelationshipEvents, IDiscordRelationshipManager, IDiscordStorageManager,
    IDiscordStoreManager, IDiscordUserEvents, IDiscordUserManager, IDiscordVoiceEvents,
    IDiscordVoiceManager, LobbyCallback, ResultCallback,
};
use crate::net;

pub const NS: &str = "discord.lobby";
pub const SOCK_LOBBY_CHAT: &str = "discord:chat";
pub const SOCK_LOBBY_NET: &str = "discord:lnet";
pub const SOCK_NET: &str = "discord:net";

pub const PRESENCE_PREFIX: &str = "peerparty:discord:";
pub const KEY_USER_ID: &str = "peerparty:discord:uid";
pub const KEY_LOBBY_SECRET: &str = "peerparty:discord:secret";
pub const KEY_LOBBY_LOCKED: &str = "peerparty:discord:locked";
pub const KEY_LOBBY_ID: &str = "peerparty:discord:lid";
pub const HIDDEN_PREFIX: &str = "peerparty:";

/// Shared state of the most recently created live `CoreObject`.
/// Held as an `Arc` so concurrent readers (`my_connect`, `takes_joins`, `overlay_changed`)
/// can never use-after-free when `core_destroy` frees `CoreObject`.
static ACTIVE_STATE: Mutex<Option<Arc<Mutex<State>>>> = Mutex::new("discord.active", None);
/// Cached overlay visibility mirrored from `overlay_changed`.
pub static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(false);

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

pub fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}

pub fn read_cstr(ptr: *const c_char) -> String {
    crate::sys::read::cstr(ptr as usize).unwrap_or_default()
}

pub fn read_fixed_cstr(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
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

pub fn my_network_peer_id() -> DiscordNetworkPeerId {
    my_user_id() as u64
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

pub fn generate_lobby_secret(lobby_id: DiscordLobbyId) -> String {
    let mut h = peerparty_core::hash::Fnv1a64::new();
    h.write_bytes(&lobby_id.to_le_bytes());
    h.write_bytes(
        &std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64)
            .to_le_bytes(),
    );
    format!("pp{:016x}", h.finish_u64())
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
    let found = lan
        .peers()
        .into_iter()
        .map(|(p, _)| p)
        .find(|&p| discord_user_id(p) == user_id)?;
    st.ids.insert(user_id, found);
    Some(found)
}

pub fn peer_from_route(route_data: &str) -> Option<PeerId> {
    let hex = route_data.strip_prefix("peerparty:")?;
    let lan = lan()?;
    if lan.me().hex().eq_ignore_ascii_case(hex) {
        return Some(lan.me());
    }
    lan.peers()
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| p.hex().eq_ignore_ascii_case(hex))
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
    pub unsafe fn from_ptr(ptr: *const c_void, version: i32) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        if version >= DISCORD_VERSION_3 {
            let a = unsafe { &*ptr.cast::<DiscordActivityV3>() };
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
                party_privacy: a.party.privacy,
                secret_match: read_fixed_cstr(&a.secrets.r#match),
                secret_join: read_fixed_cstr(&a.secrets.join),
                secret_spectate: read_fixed_cstr(&a.secrets.spectate),
                instance: a.instance,
                supported_platforms: a.supported_platforms,
            })
        } else {
            let a = unsafe { &*ptr.cast::<DiscordActivityV2>() };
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
                party_privacy: 0,
                secret_match: read_fixed_cstr(&a.secrets.r#match),
                secret_join: read_fixed_cstr(&a.secrets.join),
                secret_spectate: read_fixed_cstr(&a.secrets.spectate),
                instance: a.instance,
                supported_platforms: 1,
            })
        }
    }

    pub fn to_v2(&self, default_app_id: i64) -> DiscordActivityV2 {
        let mut out = DiscordActivityV2 {
            r#type: self.r#type,
            application_id: if self.application_id != 0 {
                self.application_id
            } else {
                default_app_id
            },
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
        write_fixed_cstr(&mut out.name, &self.name);
        write_fixed_cstr(&mut out.state, &self.state);
        write_fixed_cstr(&mut out.details, &self.details);
        write_fixed_cstr(&mut out.assets.large_image, &self.large_image);
        write_fixed_cstr(&mut out.assets.large_text, &self.large_text);
        write_fixed_cstr(&mut out.assets.small_image, &self.small_image);
        write_fixed_cstr(&mut out.assets.small_text, &self.small_text);
        write_fixed_cstr(&mut out.party.id, &self.party_id);
        write_fixed_cstr(&mut out.secrets.r#match, &self.secret_match);
        write_fixed_cstr(&mut out.secrets.join, &self.secret_join);
        write_fixed_cstr(&mut out.secrets.spectate, &self.secret_spectate);
        out
    }

    pub fn to_v3(&self, default_app_id: i64) -> DiscordActivityV3 {
        let mut out = DiscordActivityV3 {
            r#type: self.r#type,
            application_id: if self.application_id != 0 {
                self.application_id
            } else {
                default_app_id
            },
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
        write_fixed_cstr(&mut out.name, &self.name);
        write_fixed_cstr(&mut out.state, &self.state);
        write_fixed_cstr(&mut out.details, &self.details);
        write_fixed_cstr(&mut out.assets.large_image, &self.large_image);
        write_fixed_cstr(&mut out.assets.large_text, &self.large_text);
        write_fixed_cstr(&mut out.assets.small_image, &self.small_image);
        write_fixed_cstr(&mut out.assets.small_text, &self.small_text);
        write_fixed_cstr(&mut out.party.id, &self.party_id);
        write_fixed_cstr(&mut out.secrets.r#match, &self.secret_match);
        write_fixed_cstr(&mut out.secrets.join, &self.secret_join);
        write_fixed_cstr(&mut out.secrets.spectate, &self.secret_spectate);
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

    pub unsafe fn write_to(&self, out: *mut c_void, version: i32, default_app_id: i64) {
        if out.is_null() {
            return;
        }
        if version >= DISCORD_VERSION_3 {
            unsafe { *out.cast::<DiscordRelationshipV3>() = self.to_v3(default_app_id) };
        } else {
            unsafe { *out.cast::<DiscordRelationshipV2>() = self.to_v2(default_app_id) };
        }
    }
}

// ---- Lobby representation & transactions ----

#[derive(Clone, Debug)]
pub struct LocalLobby {
    pub id: DiscordLobbyId,
    pub lan_id: String,
    pub r#type: i32,
    pub owner_id: DiscordUserId,
    pub secret: String,
    pub capacity: u32,
    pub locked: bool,
    pub metadata: BTreeMap<String, String>,
    pub members: Vec<DiscordUserId>,
    pub member_names: HashMap<DiscordUserId, String>,
    pub member_metadata: HashMap<DiscordUserId, BTreeMap<String, String>>,
    /// Whether this instance is currently connected to the lobby (vs discovered via search).
    pub connected: bool,
}

impl LocalLobby {
    pub fn to_c(&self) -> DiscordLobby {
        let mut out = DiscordLobby {
            id: self.id,
            r#type: self.r#type,
            owner_id: self.owner_id,
            capacity: self.capacity,
            locked: self.locked,
            ..Default::default()
        };
        write_fixed_cstr(&mut out.secret, &self.secret);
        out
    }

    pub fn activity_secret(&self) -> String {
        format!("{}:{}", self.id, self.secret)
    }

    pub fn from_lan_lobby(lobby: &Lobby, connected: bool, lan: Option<&Lan>) -> Self {
        let mut metadata = BTreeMap::new();
        let mut secret = String::new();
        let mut locked = false;
        let mut lid = discord_lobby_id(&lobby.id);
        for a in &lobby.attrs {
            if a.key == KEY_LOBBY_SECRET {
                if let Value::Str(s) = &a.value {
                    secret = s.clone();
                }
            } else if a.key == KEY_LOBBY_LOCKED {
                if let Value::Str(s) = &a.value {
                    locked = s == "1" || s.eq_ignore_ascii_case("true");
                }
            } else if a.key == KEY_LOBBY_ID {
                if let Value::Str(s) = &a.value
                    && let Ok(parsed) = s.parse::<i64>()
                    && parsed > 0
                {
                    lid = parsed;
                }
            } else if !a.key.starts_with(HIDDEN_PREFIX) {
                metadata.insert(a.key.clone(), value_to_string(&a.value));
            }
        }
        let mut members = Vec::with_capacity(lobby.members.len());
        let mut member_names = HashMap::new();
        let mut member_metadata = HashMap::new();
        for m in &lobby.members {
            let uid = discord_user_id(m.id);
            members.push(uid);
            let name = lan
                .and_then(|l| {
                    if l.me() == m.id {
                        Some(l.name().to_string())
                    } else {
                        l.peer_name(m.id)
                    }
                })
                .unwrap_or_else(|| "Player".into());
            member_names.insert(uid, name);
            let mut mm = BTreeMap::new();
            for a in &m.attrs {
                if !a.key.starts_with(HIDDEN_PREFIX) {
                    mm.insert(a.key.clone(), value_to_string(&a.value));
                }
            }
            member_metadata.insert(uid, mm);
        }
        let lobby_type = match lobby.permission {
            Permission::Public => DISCORD_LOBBY_TYPE_PUBLIC,
            _ => DISCORD_LOBBY_TYPE_PRIVATE,
        };
        Self {
            id: lid,
            lan_id: lobby.id.clone(),
            r#type: lobby_type,
            owner_id: discord_user_id(lobby.owner),
            secret,
            capacity: lobby.max_members,
            locked,
            metadata,
            members,
            member_names,
            member_metadata,
            connected,
        }
    }

    pub fn build_lan_attrs(&self) -> Vec<Attr> {
        let mut attrs = Vec::with_capacity(self.metadata.len() + 3);
        attrs.push(Attr {
            key: KEY_LOBBY_ID.into(),
            value: Value::Str(self.id.to_string()),
            public: true,
        });
        attrs.push(Attr {
            key: KEY_LOBBY_SECRET.into(),
            value: Value::Str(self.secret.clone()),
            public: true,
        });
        attrs.push(Attr {
            key: KEY_LOBBY_LOCKED.into(),
            value: Value::Str(if self.locked { "1" } else { "0" }.into()),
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

pub fn parse_activity_secret(s: &str) -> Option<(DiscordLobbyId, &str)> {
    let (id_str, secret) = s.split_once(':')?;
    let id = id_str.parse::<i64>().ok()?;
    if id <= 0 || secret.is_empty() {
        return None;
    }
    Some((id, secret))
}

// ---- Heap-allocated Transaction & Search Query Objects ----

#[derive(Clone, Debug)]
pub enum MetaOp {
    Set(String, String),
    Delete(String),
}

#[repr(C)]
pub struct LobbyTransactionObj {
    pub vtable: IDiscordLobbyTransaction,
    pub lobby_type: Option<i32>,
    pub owner_id: Option<DiscordUserId>,
    pub capacity: Option<u32>,
    pub locked: Option<bool>,
    pub meta_ops: Vec<MetaOp>,
}

#[repr(C)]
pub struct LobbyMemberTransactionObj {
    pub vtable: IDiscordLobbyMemberTransaction,
    pub meta_ops: Vec<MetaOp>,
}

#[derive(Clone, Debug)]
pub struct SearchFilter {
    pub key: String,
    pub comparison: i32,
    pub cast: i32,
    pub value: String,
}

#[derive(Clone, Debug)]
pub struct SearchSort {
    pub key: String,
    pub cast: i32,
    pub target: String,
}

#[repr(C)]
pub struct LobbySearchQueryObj {
    pub vtable: IDiscordLobbySearchQuery,
    pub filters: Vec<SearchFilter>,
    pub sort: Option<SearchSort>,
    pub limit: Option<u32>,
    pub distance: i32,
}

pub fn lobby_matches_filters(lobby: &LocalLobby, filters: &[SearchFilter]) -> bool {
    if lobby.r#type != DISCORD_LOBBY_TYPE_PUBLIC || lobby.locked {
        return false;
    }
    for f in filters {
        let Some(actual) = lobby.metadata.get(&f.key) else {
            return false;
        };
        let ok = if f.cast == DISCORD_SEARCH_CAST_NUMBER {
            let (Ok(a), Ok(b)) = (actual.parse::<f64>(), f.value.parse::<f64>()) else {
                return false;
            };
            match f.comparison {
                DISCORD_SEARCH_CMP_LE => a <= b,
                DISCORD_SEARCH_CMP_LT => a < b,
                DISCORD_SEARCH_CMP_EQ => (a - b).abs() < f64::EPSILON,
                DISCORD_SEARCH_CMP_GT => a > b,
                DISCORD_SEARCH_CMP_GE => a >= b,
                DISCORD_SEARCH_CMP_NE => (a - b).abs() >= f64::EPSILON,
                _ => false,
            }
        } else {
            match f.comparison {
                DISCORD_SEARCH_CMP_LE => actual.as_str() <= f.value.as_str(),
                DISCORD_SEARCH_CMP_LT => actual.as_str() < f.value.as_str(),
                DISCORD_SEARCH_CMP_EQ => actual == &f.value,
                DISCORD_SEARCH_CMP_GT => actual.as_str() > f.value.as_str(),
                DISCORD_SEARCH_CMP_GE => actual.as_str() >= f.value.as_str(),
                DISCORD_SEARCH_CMP_NE => actual != &f.value,
                _ => false,
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

pub fn sort_search_results(results: &mut [LocalLobby], sort: Option<&SearchSort>) {
    let Some(sort) = sort else { return };
    if sort.cast == DISCORD_SEARCH_CAST_NUMBER {
        let target = sort.target.parse::<f64>().unwrap_or(0.0);
        results.sort_by(|a, b| {
            let da = a
                .metadata
                .get(&sort.key)
                .and_then(|v| v.parse::<f64>().ok())
                .map_or(f64::INFINITY, |v| (v - target).abs());
            let db = b
                .metadata
                .get(&sort.key)
                .and_then(|v| v.parse::<f64>().ok())
                .map_or(f64::INFINITY, |v| (v - target).abs());
            da.total_cmp(&db)
        });
    } else {
        results.sort_by(|a, b| {
            let va = a.metadata.get(&sort.key).map_or("", String::as_str);
            let vb = b.metadata.get(&sort.key).map_or("", String::as_str);
            va.cmp(vb)
        });
    }
}

// ---- Pending async operations ----

pub struct PendingJoin {
    pub discord_id: DiscordLobbyId,
    pub callback_data: usize,
    pub callback: LobbyCallback,
}

pub struct PendingSearch {
    pub filters: Vec<SearchFilter>,
    pub sort: Option<SearchSort>,
    pub limit: Option<u32>,
    pub callback_data: usize,
    pub callback: ResultCallback,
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

// ---- Core State & Object ----

pub struct State {
    pub version: i32,
    pub client_id: DiscordClientId,
    pub event_data: usize,
    pub user_events: Option<IDiscordUserEvents>,
    pub activity_events: Option<IDiscordActivityEvents>,
    pub relationship_events: Option<IDiscordRelationshipEvents>,
    pub lobby_events: Option<IDiscordLobbyEvents>,
    pub network_events: Option<IDiscordNetworkEvents>,
    pub overlay_events: Option<IDiscordOverlayEvents>,
    pub voice_events: Option<IDiscordVoiceEvents>,
    pub achievement_events: Option<IDiscordAchievementEvents>,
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
}

impl State {
    pub fn new(version: i32, client_id: DiscordClientId) -> Self {
        Self {
            version,
            client_id,
            event_data: 0,
            user_events: None,
            activity_events: None,
            relationship_events: None,
            lobby_events: None,
            network_events: None,
            overlay_events: None,
            voice_events: None,
            achievement_events: None,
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
        }
    }

    pub fn push_cb(&mut self, f: impl FnOnce() + Send + 'static) {
        self.queue.push_back(Box::new(f));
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
                self.ids.insert(uid, peer);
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
        self.relationships = rels.clone();
        self.filtered_relationships = rels;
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
