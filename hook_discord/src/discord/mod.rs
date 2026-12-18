//! Discord Game SDK (`discord_game_sdk.dll`) on PeerParty's LAN.
//!
//! `discord_game_sdk.dll` exports a single entry point:
//! `DiscordCreate(DiscordVersion version, DiscordCreateParams* params, IDiscordCore** result)`.
//! Detouring `DiscordCreate` returns a local `IDiscordCore` backed by PeerParty's LAN
//! engine: LAN peers appear as friends in `IDiscordRelationshipManager`, rich presence
//! and join secrets travel through LAN presence and PeerParty's invite system,
//! `IDiscordLobbyManager` uses LAN lobbies (`discord.lobby`) and channels,
//! `IDiscordNetworkManager` routes P2P packets over LAN channels, `IDiscordOverlayManager`
//! mirrors PeerParty's overlay, and `IDiscordStorageManager` stores per-player files
//! locally. `IDiscordStoreManager` reports offline / no entitlements and never unlocks
//! SKUs or DLC.

pub mod abi;
mod managers;
mod state;
#[cfg(test)]
mod tests;

use std::ffi::{CString, c_void};
use std::sync::atomic::Ordering;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, JoinResult, Lobby, MemberStatus};

use abi::{
    DISCORD_ACTIVITY_ACTION_JOIN, DISCORD_RESULT_INVALID_PAYLOAD, DISCORD_RESULT_INVALID_VERSION,
    DISCORD_RESULT_LOBBY_FULL, DISCORD_RESULT_NOT_FOUND, DISCORD_RESULT_OK, DISCORD_VERSION_2,
    DISCORD_VERSION_3, DiscordCreateParams, DiscordLobby, DiscordVersion, IDiscordActivityEvents,
    IDiscordCore, IDiscordLobbyEvents, IDiscordNetworkEvents, IDiscordOverlayEvents,
    IDiscordRelationshipEvents, IDiscordUserEvents,
};
use managers::{
    achievement_vtable, activity_vtable, app_vtable, core_vtable, image_vtable, lobby_vtable,
    network_vtable, overlay_vtable, relationship_vtable, storage_vtable, store_vtable, user_vtable,
    voice_vtable,
};
use state::{
    ACTIVE_CORE, AchievementManagerObj, ActivityData, ActivityManagerObj, AppManagerObj,
    CoreObject, ImageManagerObj, LobbyManagerObj, LocalLobby, NetworkManagerObj, OVERLAY_VISIBLE,
    OverlayManagerObj, RelationshipManagerObj, SOCK_LOBBY_CHAT, SOCK_LOBBY_NET, SOCK_NET, State,
    StorageManagerObj, StoreManagerObj, UserManagerObj, VoiceManagerObj, active_core,
    discord_lobby_id, discord_user_id, lan, lobby_matches_filters, lock_sdk, make_user,
    my_route_data, network_peer_id, sort_search_results,
};

pub use state::NS;

use crate::net::{self, Front};
use crate::sys::detour::DetourSlot;
use crate::sys::ffi::ffi_fn;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;
use crate::{invite, log};

type DiscordCreateFn = unsafe extern "system" fn(
    DiscordVersion,
    *mut DiscordCreateParams,
    *mut *mut IDiscordCore,
) -> i32;

static DISCORD_CREATE: DetourSlot<DiscordCreateFn> = DetourSlot::new();

/// Hooks `DiscordCreate` in `discord_game_sdk.dll`. Returns the patched export addresses.
pub fn attach(_base: usize, name: &str, exports: &[Export]) -> Vec<usize> {
    let mut patched = Vec::new();
    if let Some(exp) = exports.iter().find(|e| e.name == "DiscordCreate") {
        let addr = exp.addr as usize;
        if DISCORD_CREATE.arm_at(
            addr,
            detour_discord_create as DiscordCreateFn,
            "discord",
            "DiscordCreate",
        ) {
            patched.push(addr);
        } else {
            log!("discord DiscordCreate: not hooked");
        }
    }
    if !patched.is_empty() {
        net::subscribe(Front::Discord);
        log!(
            "discord on for {name}: LAN players are friends, lobbies/invites/P2P go over the LAN ({} export hooked)",
            patched.len()
        );
    }
    patched
}

ffi_fn! {
    unsafe extern "system" fn detour_discord_create(
        version: DiscordVersion,
        params: *mut DiscordCreateParams,
        result: *mut *mut IDiscordCore,
    ) -> i32 {
        let _err = LastErrorGuard::new();
        unsafe { create_core(version, params, result) }
    }
}

pub(crate) unsafe fn create_core(
    version: DiscordVersion,
    params: *mut DiscordCreateParams,
    result: *mut *mut IDiscordCore,
) -> i32 {
    if params.is_null() || result.is_null() {
        return DISCORD_RESULT_INVALID_PAYLOAD;
    }
    if version != DISCORD_VERSION_2 && version != DISCORD_VERSION_3 {
        log!("discord: unsupported DiscordCreate version {version}");
        return DISCORD_RESULT_INVALID_VERSION;
    }
    let p = unsafe { &*params };
    let mut st = State::new(version, p.client_id);
    st.event_data = p.event_data as usize;
    st.user_events = p.user_events as usize;
    st.activity_events = p.activity_events as usize;
    st.relationship_events = p.relationship_events as usize;
    st.lobby_events = p.lobby_events as usize;
    st.network_events = p.network_events as usize;
    st.overlay_events = p.overlay_events as usize;
    st.voice_events = p.voice_events as usize;
    st.achievement_events = p.achievement_events as usize;

    let null_core = std::ptr::null_mut();
    let mut boxed = Box::new(CoreObject {
        vtable: core_vtable(),
        state: Mutex::new("discord.state", st),
        app: AppManagerObj {
            vtable: app_vtable(),
            core: null_core,
        },
        user: UserManagerObj {
            vtable: user_vtable(),
            core: null_core,
        },
        image: ImageManagerObj {
            vtable: image_vtable(),
            core: null_core,
        },
        activity: ActivityManagerObj {
            vtable: activity_vtable(),
            core: null_core,
        },
        relationship: RelationshipManagerObj {
            vtable: relationship_vtable(),
            core: null_core,
        },
        lobby: LobbyManagerObj {
            vtable: lobby_vtable(),
            core: null_core,
        },
        network: NetworkManagerObj {
            vtable: network_vtable(),
            core: null_core,
        },
        overlay: OverlayManagerObj {
            vtable: overlay_vtable(),
            core: null_core,
        },
        storage: StorageManagerObj {
            vtable: storage_vtable(),
            core: null_core,
        },
        store: StoreManagerObj {
            vtable: store_vtable(),
            core: null_core,
        },
        voice: VoiceManagerObj {
            vtable: voice_vtable(),
            core: null_core,
        },
        achievement: AchievementManagerObj {
            vtable: achievement_vtable(),
            core: null_core,
        },
    });
    let raw: *mut CoreObject = &mut *boxed;
    boxed.app.core = raw;
    boxed.user.core = raw;
    boxed.image.core = raw;
    boxed.activity.core = raw;
    boxed.relationship.core = raw;
    boxed.lobby.core = raw;
    boxed.network.core = raw;
    boxed.overlay.core = raw;
    boxed.storage.core = raw;
    boxed.store.core = raw;
    boxed.voice.core = raw;
    boxed.achievement.core = raw;

    let leaked = Box::into_raw(boxed);
    ACTIVE_CORE.store(leaked as usize, Ordering::Release);
    if lan().is_some() {
        lock_sdk(&unsafe { &*leaked }.state, "discord.init").publish_presence();
    }
    unsafe { *result = leaked.cast::<IDiscordCore>() };
    log!(
        "discord: created local IDiscordCore (v{version}, client_id={})",
        p.client_id
    );
    DISCORD_RESULT_OK
}

/// Pumps LAN events, incoming P2P/lobby packets, and queued callbacks on the game thread.
pub(crate) fn pump_core(core: &CoreObject) {
    // 1. One-time bootstrap notifications.
    {
        let mut st = lock_sdk(&core.state, "discord.pump");
        if !st.bootstrapped {
            st.bootstrapped = true;
            st.refresh_relationships();
            let event_data = st.event_data;
            let user_events = st.user_events;
            let rel_events = st.relationship_events;
            let net_events = st.network_events;
            let route = my_route_data();
            st.push_cb(move || {
                if user_events != 0
                    && let Some(f) = unsafe {
                        (*(user_events as *const IDiscordUserEvents)).on_current_user_update
                    }
                {
                    unsafe { f(event_data as *mut c_void) };
                }
                if rel_events != 0
                    && let Some(f) =
                        unsafe { (*(rel_events as *const IDiscordRelationshipEvents)).on_refresh }
                {
                    unsafe { f(event_data as *mut c_void) };
                }
                if net_events != 0
                    && let Some(f) =
                        unsafe { (*(net_events as *const IDiscordNetworkEvents)).on_route_update }
                    && let Ok(c) = CString::new(route)
                {
                    unsafe { f(event_data as *mut c_void, c.as_ptr()) };
                }
            });
        }
    }

    // 2. Drain LAN events for Front::Discord.
    let events = net::take(Front::Discord);
    if !events.is_empty() {
        let mut st = lock_sdk(&core.state, "discord.pump");
        for ev in events {
            handle_lan_event(&mut st, ev);
        }
    }

    // 3. Drain incoming LAN packets on Discord sockets.
    if let Some(lan) = lan() {
        let mut pkts = Vec::new();
        lan.receive_batch_where(
            None,
            128,
            |sock| sock == SOCK_LOBBY_CHAT || sock == SOCK_LOBBY_NET || sock == SOCK_NET,
            &mut pkts,
        );
        if !pkts.is_empty() {
            let mut st = lock_sdk(&core.state, "discord.pump");
            let event_data = st.event_data;
            let lobby_events = st.lobby_events;
            let net_events = st.network_events;
            for pkt in pkts {
                let sender_uid = discord_user_id(pkt.peer);
                let sender_peer_id = network_peer_id(pkt.peer);
                st.ids.insert(sender_uid, pkt.peer);
                if pkt.socket.as_ref() == SOCK_LOBBY_CHAT && pkt.data.len() >= 8 {
                    let mut raw_id = [0u8; 8];
                    raw_id.copy_from_slice(&pkt.data[..8]);
                    let lid = i64::from_le_bytes(raw_id);
                    let mut body = pkt.data[8..].to_vec();
                    st.push_cb(move || {
                        if lobby_events != 0
                            && let Some(on_msg) = unsafe {
                                (*(lobby_events as *const IDiscordLobbyEvents)).on_lobby_message
                            }
                        {
                            unsafe {
                                on_msg(
                                    event_data as *mut c_void,
                                    lid,
                                    sender_uid,
                                    body.as_mut_ptr(),
                                    body.len() as u32,
                                );
                            }
                        }
                    });
                } else if pkt.socket.as_ref() == SOCK_LOBBY_NET && pkt.data.len() >= 8 {
                    let mut raw_id = [0u8; 8];
                    raw_id.copy_from_slice(&pkt.data[..8]);
                    let lid = i64::from_le_bytes(raw_id);
                    let ch = pkt.channel;
                    let mut body = pkt.data[8..].to_vec();
                    st.push_cb(move || {
                        if lobby_events != 0
                            && let Some(on_net) = unsafe {
                                (*(lobby_events as *const IDiscordLobbyEvents)).on_network_message
                            }
                        {
                            unsafe {
                                on_net(
                                    event_data as *mut c_void,
                                    lid,
                                    sender_uid,
                                    ch,
                                    body.as_mut_ptr(),
                                    body.len() as u32,
                                );
                            }
                        }
                    });
                } else if pkt.socket.as_ref() == SOCK_NET {
                    let ch = pkt.channel;
                    let mut body = pkt.data;
                    st.push_cb(move || {
                        if net_events != 0
                            && let Some(on_msg) = unsafe {
                                (*(net_events as *const IDiscordNetworkEvents)).on_message
                            }
                        {
                            unsafe {
                                on_msg(
                                    event_data as *mut c_void,
                                    sender_peer_id,
                                    ch,
                                    body.as_mut_ptr(),
                                    body.len() as u32,
                                );
                            }
                        }
                    });
                }
            }
        }
    }

    // 4. Run queued callbacks with the state lock released so callbacks may re-enter the SDK.
    let pending: Vec<Box<dyn FnOnce() + Send>> = {
        let mut st = lock_sdk(&core.state, "discord.pump");
        st.queue.drain(..).collect()
    };
    for cb in pending {
        cb();
    }
}

fn handle_lan_event(st: &mut State, ev: Event) {
    let event_data = st.event_data;
    match ev {
        Event::PeerJoined(_) | Event::PeerLeft(_) => {
            st.refresh_relationships();
            let rel_events = st.relationship_events;
            st.push_cb(move || {
                if rel_events != 0
                    && let Some(f) =
                        unsafe { (*(rel_events as *const IDiscordRelationshipEvents)).on_refresh }
                {
                    unsafe { f(event_data as *mut c_void) };
                }
            });
        }
        Event::PresenceChanged(peer) => {
            st.refresh_relationships();
            let uid = discord_user_id(peer);
            let rel = st.relationships.iter().find(|r| r.user_id == uid).cloned();
            let rel_events = st.relationship_events;
            let version = st.version;
            let app_id = st.client_id;
            if let Some(rel) = rel {
                st.push_cb(move || {
                    if rel_events != 0
                        && let Some(f) = unsafe {
                            (*(rel_events as *const IDiscordRelationshipEvents))
                                .on_relationship_update
                        }
                    {
                        if version >= DISCORD_VERSION_3 {
                            let mut c = rel.to_v3(app_id);
                            unsafe {
                                f(
                                    event_data as *mut c_void,
                                    (&mut c as *mut abi::DiscordRelationshipV3).cast(),
                                )
                            };
                        } else {
                            let mut c = rel.to_v2(app_id);
                            unsafe {
                                f(
                                    event_data as *mut c_void,
                                    (&mut c as *mut abi::DiscordRelationshipV2).cast(),
                                )
                            };
                        }
                    }
                });
            }
        }
        Event::SearchDone { search, results } => {
            let Some(pending) = st.pending_searches.remove(&search) else {
                return;
            };
            let lan_ref = lan();
            let mut locals: Vec<LocalLobby> = results
                .iter()
                .filter(|l| l.namespace == NS)
                .map(|l| LocalLobby::from_lan_lobby(l, false, lan_ref))
                .filter(|l| lobby_matches_filters(l, &pending.filters))
                .collect();
            sort_search_results(&mut locals, pending.sort.as_ref());
            if let Some(lim) = pending.limit {
                locals.truncate(lim as usize);
            }
            let mut ids = Vec::with_capacity(locals.len());
            for local in locals {
                ids.push(local.id);
                st.lan_to_discord_lobby
                    .insert(local.lan_id.clone(), local.id);
                // Preserve `connected: true` if we're already in this lobby.
                if let Some(existing) = st.lobbies.get(&local.id)
                    && existing.connected
                {
                    continue;
                }
                st.lobbies.insert(local.id, local);
            }
            st.search_results = ids;
            let cb_data = pending.callback_data;
            let cb = pending.callback;
            st.push_cb(move || {
                if let Some(f) = cb {
                    unsafe { f(cb_data as *mut c_void, DISCORD_RESULT_OK) };
                }
            });
        }
        Event::JoinDone { lobby, result } => {
            let Some(waiters) = st.pending_joins.remove(&lobby) else {
                return;
            };
            let lan_ref = lan();
            let (code, c_lobby) = match result {
                JoinResult::Ok => {
                    if let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby)) {
                        let local = LocalLobby::from_lan_lobby(&l, true, lan_ref);
                        let c = local.to_c();
                        st.lan_to_discord_lobby
                            .insert(local.lan_id.clone(), local.id);
                        st.lobbies.insert(local.id, local);
                        (DISCORD_RESULT_OK, c)
                    } else {
                        (DISCORD_RESULT_NOT_FOUND, DiscordLobby::default())
                    }
                }
                JoinResult::Full => (DISCORD_RESULT_LOBBY_FULL, DiscordLobby::default()),
                _ => (DISCORD_RESULT_NOT_FOUND, DiscordLobby::default()),
            };
            for w in waiters {
                let cb = w.callback;
                let data = w.callback_data;
                let mut out = c_lobby;
                if code == DISCORD_RESULT_OK && out.id == 0 {
                    out.id = w.discord_id;
                }
                st.push_cb(move || {
                    if let Some(f) = cb {
                        let mut l = out;
                        unsafe { f(data as *mut c_void, code, &mut l) };
                    }
                });
            }
        }
        Event::LobbyUpdated { lobby } => {
            let lan_ref = lan();
            let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby)) else {
                return;
            };
            if l.namespace != NS {
                return;
            }
            let local = LocalLobby::from_lan_lobby(&l, true, lan_ref);
            let lid = local.id;
            st.lan_to_discord_lobby.insert(local.lan_id.clone(), lid);
            st.lobbies.insert(lid, local);
            let lobby_events = st.lobby_events;
            st.push_cb(move || {
                if lobby_events != 0
                    && let Some(f) =
                        unsafe { (*(lobby_events as *const IDiscordLobbyEvents)).on_lobby_update }
                {
                    unsafe { f(event_data as *mut c_void, lid) };
                }
            });
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            let lan_ref = lan();
            let lid = st
                .lan_to_discord_lobby
                .get(&lobby)
                .copied()
                .unwrap_or_else(|| discord_lobby_id(&lobby));
            let uid = discord_user_id(member);
            if let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby))
                && l.namespace == NS
            {
                let local = LocalLobby::from_lan_lobby(&l, true, lan_ref);
                st.lobbies.insert(local.id, local);
            }
            let lobby_events = st.lobby_events;
            match status {
                MemberStatus::Joined => {
                    st.push_cb(move || {
                        if lobby_events != 0
                            && let Some(f) = unsafe {
                                (*(lobby_events as *const IDiscordLobbyEvents)).on_member_connect
                            }
                        {
                            unsafe { f(event_data as *mut c_void, lid, uid) };
                        }
                    });
                }
                MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
                    st.push_cb(move || {
                        if lobby_events != 0
                            && let Some(f) = unsafe {
                                (*(lobby_events as *const IDiscordLobbyEvents)).on_member_disconnect
                            }
                        {
                            unsafe { f(event_data as *mut c_void, lid, uid) };
                        }
                    });
                }
                MemberStatus::Closed => {
                    st.lobbies.remove(&lid);
                    st.lan_to_discord_lobby.remove(&lobby);
                    st.push_cb(move || {
                        if lobby_events != 0
                            && let Some(f) = unsafe {
                                (*(lobby_events as *const IDiscordLobbyEvents)).on_lobby_delete
                            }
                        {
                            unsafe { f(event_data as *mut c_void, lid, 0) };
                        }
                    });
                }
                MemberStatus::Promoted => {
                    st.push_cb(move || {
                        if lobby_events != 0
                            && let Some(f) = unsafe {
                                (*(lobby_events as *const IDiscordLobbyEvents)).on_lobby_update
                            }
                        {
                            unsafe { f(event_data as *mut c_void, lid) };
                        }
                    });
                }
            }
        }
        Event::MemberUpdated { lobby, member } => {
            let lan_ref = lan();
            let lid = st
                .lan_to_discord_lobby
                .get(&lobby)
                .copied()
                .unwrap_or_else(|| discord_lobby_id(&lobby));
            let uid = discord_user_id(member);
            if let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby))
                && l.namespace == NS
            {
                let local = LocalLobby::from_lan_lobby(&l, true, lan_ref);
                st.lobbies.insert(local.id, local);
            }
            let lobby_events = st.lobby_events;
            st.push_cb(move || {
                if lobby_events != 0
                    && let Some(f) =
                        unsafe { (*(lobby_events as *const IDiscordLobbyEvents)).on_member_update }
                {
                    unsafe { f(event_data as *mut c_void, lid, uid) };
                }
            });
        }
        Event::Invite {
            from,
            connect,
            lobby,
        } => {
            let secret = if !connect.is_empty() {
                connect.clone()
            } else if let Some(l) = &lobby
                && l.namespace == NS
            {
                LocalLobby::from_lan_lobby(l, false, lan()).activity_secret()
            } else {
                return;
            };
            let decision = invite::decision(from, &secret, lobby.as_ref());
            let sender_uid = discord_user_id(from);
            let sender_name = lan()
                .and_then(|l| l.peer_name(from))
                .unwrap_or_else(|| "Player".into());
            st.ids.insert(sender_uid, from);
            st.pending_invites.insert(sender_uid, secret.clone());

            let act_events = st.activity_events;
            let version = st.version;
            let app_id = st.client_id;
            let mut act = ActivityData {
                application_id: app_id,
                secret_join: secret.clone(),
                ..Default::default()
            };
            if let Some(l) = lan() {
                act = ActivityData::from_presence_kv(&l.presence(from), app_id);
                if act.secret_join.is_empty() {
                    act.secret_join = secret.clone();
                }
            }
            let deliver_received = decision.received();
            let deliver_accept = decision.accept();
            st.push_cb(move || {
                if act_events == 0 {
                    return;
                }
                let tbl = unsafe { &*(act_events as *const IDiscordActivityEvents) };
                if deliver_received && let Some(on_inv) = tbl.on_activity_invite {
                    let mut user = make_user(sender_uid, &sender_name);
                    if version >= DISCORD_VERSION_3 {
                        let mut c = act.to_v3(app_id);
                        unsafe {
                            on_inv(
                                event_data as *mut c_void,
                                DISCORD_ACTIVITY_ACTION_JOIN,
                                &mut user,
                                (&mut c as *mut abi::DiscordActivityV3).cast(),
                            );
                        }
                    } else {
                        let mut c = act.to_v2(app_id);
                        unsafe {
                            on_inv(
                                event_data as *mut c_void,
                                DISCORD_ACTIVITY_ACTION_JOIN,
                                &mut user,
                                (&mut c as *mut abi::DiscordActivityV2).cast(),
                            );
                        }
                    }
                }
                if deliver_accept
                    && let Some(on_join) = tbl.on_activity_join
                    && let Ok(c) = CString::new(secret)
                {
                    unsafe { on_join(event_data as *mut c_void, c.as_ptr()) };
                }
            });
        }
        Event::ChanRequest { .. } | Event::ChanOpen { .. } | Event::ChanClosed { .. } => {}
    }
}

/// Our published Discord activity join secret, if any (for PeerParty overlay invites).
pub fn my_connect() -> Option<String> {
    let core = active_core()?;
    let st = lock_sdk(&core.state, "discord.connect");
    st.activity
        .as_ref()
        .map(|a| a.secret_join.clone())
        .filter(|s| !s.is_empty())
}

/// Our currently connected Discord LAN lobby, if any.
pub fn current_lobby() -> Option<Lobby> {
    let lan = lan()?;
    lan.my_lobbies(NS).into_iter().next()
}

/// Whether the game has registered Discord activity join/invite listeners.
pub fn takes_joins() -> bool {
    let Some(core) = active_core() else {
        return false;
    };
    let st = lock_sdk(&core.state, "discord.joins");
    if st.activity_events == 0 {
        return false;
    }
    let tbl = unsafe { &*(st.activity_events as *const IDiscordActivityEvents) };
    tbl.on_activity_join.is_some() || tbl.on_activity_invite.is_some()
}

/// Called by PeerParty's overlay when visibility changes; forwards as `IDiscordOverlayEvents::on_toggle`.
pub fn overlay_changed(visible: bool) {
    OVERLAY_VISIBLE.store(visible, Ordering::Release);
    let Some(core) = active_core() else {
        return;
    };
    let mut st = lock_sdk(&core.state, "discord.overlay");
    let events = st.overlay_events;
    let event_data = st.event_data;
    if events == 0 {
        return;
    }
    let locked = !visible;
    st.push_cb(move || {
        if let Some(on_toggle) = unsafe { (*(events as *const IDiscordOverlayEvents)).on_toggle } {
            unsafe { on_toggle(event_data as *mut c_void, locked) };
        }
    });
}
