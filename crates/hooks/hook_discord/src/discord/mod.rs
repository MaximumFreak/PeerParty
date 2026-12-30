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
pub(crate) mod state;
mod state_caps;
#[cfg(test)]
mod tests;

use std::ffi::{CString, c_void};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, JoinResult, Lobby, MemberStatus, PeerId};

use abi::{
    DISCORD_ACTIVITY_ACTION_JOIN, DISCORD_RESULT_INVALID_PAYLOAD, DISCORD_RESULT_INVALID_VERSION,
    DISCORD_RESULT_LOBBY_FULL, DISCORD_RESULT_NOT_FOUND, DISCORD_RESULT_OK, DISCORD_VERSION_2,
    DISCORD_VERSION_3, DiscordCreateParams, DiscordLobby, DiscordVersion, IDiscordCore,
};
use managers::{
    achievement_vtable, activity_vtable, app_vtable, core_vtable, image_vtable, lobby_vtable,
    network_vtable, overlay_vtable, relationship_vtable, storage_vtable, store_vtable, user_vtable,
    voice_vtable,
};
use state::{
    AchievementManagerObj, ActivityData, ActivityManagerObj, AppManagerObj, CoreObject,
    ImageManagerObj, LobbyManagerObj, LocalLobby, NetworkManagerObj, OVERLAY_VISIBLE,
    OverlayManagerObj, RelationshipManagerObj, SOCK_LOBBY_CHAT, SOCK_LOBBY_NET, SOCK_NET, State,
    StorageManagerObj, StoreManagerObj, UserManagerObj, VoiceManagerObj, active_state,
    discord_lobby_id, discord_user_id, lan, lobby_matches_filters, lock_sdk, make_user,
    my_route_data, my_user_id, network_peer_id, set_active_state, sort_search_results,
};

pub use state::NS;

use crate::net::{self, Front};
use crate::sys::detour::DetourSlot;
use crate::sys::ffi::ffi_fn;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;
use crate::{invite, log};

type DiscordCreateFn =
    unsafe extern "C" fn(DiscordVersion, *mut DiscordCreateParams, *mut *mut IDiscordCore) -> i32;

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
        crate::events::register(crate::events::Consumer::Core);
        net::subscribe(Front::Discord);
        log!(
            "discord on for {name}: LAN players are friends, lobbies/invites/P2P go over the LAN ({} export hooked)",
            patched.len()
        );
    }
    patched
}

ffi_fn! {
    unsafe extern "C" fn detour_discord_create(
        version: DiscordVersion,
        params: *mut DiscordCreateParams,
        result: *mut *mut IDiscordCore,
    ) -> i32 {
        let _err = LastErrorGuard::new();
        // SAFETY: Caller passes the DiscordCreate ABI pointers (`params`, `result`).
        unsafe { create_core(version, params, result) }
    }
}

/// Creates a local `IDiscordCore` backed by PeerParty's LAN engine.
///
/// # Safety
///
/// When non-null, `params` must point to a valid `DiscordCreateParams`, any non-null
/// event-table pointers inside it are stored and read lazily until the returned
/// `IDiscordCore` is destroyed (so they must remain valid for that lifetime), and `result`
/// must be writable and properly aligned for `*mut IDiscordCore`.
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
    // SAFETY: Non-null `params` is guaranteed readable by the caller contract.
    let p = unsafe { &*params };
    let mut st = State::new(version, p.client_id);
    st.event_data = p.event_data as usize;
    // Store the caller's event-table pointers and read them lazily when callbacks fire,
    // matching the real SDK: managed wrappers allocate these tables with uninitialized
    // heap memory (e.g. `AllocHGlobal`) and populate them only after `DiscordCreate` returns.
    st.user_events_ptr = p.user_events as usize;
    st.activity_events_ptr = p.activity_events as usize;
    st.relationship_events_ptr = p.relationship_events as usize;
    st.lobby_events_ptr = p.lobby_events as usize;
    st.network_events_ptr = p.network_events as usize;
    st.overlay_events_ptr = p.overlay_events as usize;

    let state = Arc::new(Mutex::new("discord.state", st));
    let null_core = std::ptr::null_mut();
    let mut boxed = Box::new(CoreObject {
        vtable: core_vtable(),
        state: Arc::clone(&state),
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
    set_active_state(Arc::clone(&state));
    if lan().is_some() {
        lock_sdk(&state, "discord.init").publish_presence();
    }
    // SAFETY: Non-null `result` is guaranteed writable by the caller contract.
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
            let user_events = st.user_events();
            let rel_events = st.relationship_events();
            let net_events = st.network_events();
            let route = my_route_data();
            st.push_cb(move || {
                if let Some(f) = user_events.and_then(|e| e.on_current_user_update) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void) };
                }
                if let Some(f) = rel_events.and_then(|e| e.on_refresh) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void) };
                }
                if let Some(f) = net_events.and_then(|e| e.on_route_update)
                    && let Ok(c) = CString::new(route)
                {
                    // SAFETY: Callback receives valid `event_data` and NUL-terminated route string.
                    unsafe { f(event_data as *mut c_void, c.as_ptr()) };
                }
            });
        }
    }

    // 2. Drain LAN events for Front::Discord via shared fan-out so Social SDK doesn't miss them.
    let events = crate::events::take(crate::events::Consumer::Core);
    if !events.is_empty() {
        let mut pending_accept = Vec::new();
        {
            let mut st = lock_sdk(&core.state, "discord.pump");
            for ev in events {
                handle_lan_event(&mut st, ev, &mut pending_accept);
            }
        }
        if !pending_accept.is_empty()
            && let Some(lan) = lan()
        {
            for (peer, socket) in pending_accept {
                lan.accept(peer, &socket);
            }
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
            let lobby_events = st.lobby_events();
            let net_events = st.network_events();
            for pkt in pkts {
                let sender_uid = discord_user_id(pkt.peer);
                let sender_peer_id = network_peer_id(pkt.peer);
                if pkt.socket.as_ref() == SOCK_LOBBY_CHAT
                    && let Some(raw_id) = pkt.data.get(..8).and_then(|s| s.try_into().ok())
                {
                    let lid = i64::from_le_bytes(raw_id);
                    if !can_dispatch_lobby_packet(&st, lid, sender_uid, false) {
                        continue;
                    }
                    st.insert_id(sender_uid, pkt.peer);
                    let mut body = pkt.data;
                    let Ok(body_len) = u32::try_from(body.len() - 8) else {
                        continue;
                    };
                    st.push_cb(move || {
                        if let Some(on_msg) = lobby_events.and_then(|e| e.on_lobby_message)
                            && let Some(body_slice) = body.get_mut(8..)
                        {
                            // SAFETY: `body` lives for the duration of the callback call.
                            unsafe {
                                on_msg(
                                    event_data as *mut c_void,
                                    lid,
                                    sender_uid,
                                    body_slice.as_mut_ptr(),
                                    body_len,
                                );
                            }
                        }
                    });
                } else if pkt.socket.as_ref() == SOCK_LOBBY_NET
                    && let Some(raw_id) = pkt.data.get(..8).and_then(|s| s.try_into().ok())
                {
                    let lid = i64::from_le_bytes(raw_id);
                    if !can_dispatch_lobby_packet(&st, lid, sender_uid, true) {
                        continue;
                    }
                    st.insert_id(sender_uid, pkt.peer);
                    let ch = pkt.channel;
                    let mut body = pkt.data;
                    let Ok(body_len) = u32::try_from(body.len() - 8) else {
                        continue;
                    };
                    st.push_cb(move || {
                        if let Some(on_net) = lobby_events.and_then(|e| e.on_network_message)
                            && let Some(body_slice) = body.get_mut(8..)
                        {
                            // SAFETY: `body` lives for the duration of the callback call.
                            unsafe {
                                on_net(
                                    event_data as *mut c_void,
                                    lid,
                                    sender_uid,
                                    ch,
                                    body_slice.as_mut_ptr(),
                                    body_len,
                                );
                            }
                        }
                    });
                } else if pkt.socket.as_ref() == SOCK_NET {
                    st.insert_id(sender_uid, pkt.peer);
                    let ch = pkt.channel;
                    let mut body = pkt.data;
                    let Ok(body_len) = u32::try_from(body.len()) else {
                        continue;
                    };
                    st.push_cb(move || {
                        if let Some(on_msg) = net_events.and_then(|e| e.on_message) {
                            // SAFETY: `body` lives for the duration of the callback call.
                            unsafe {
                                on_msg(
                                    event_data as *mut c_void,
                                    sender_peer_id,
                                    ch,
                                    body.as_mut_ptr(),
                                    body_len,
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

pub(crate) fn can_dispatch_lobby_packet(
    st: &State,
    lid: i64,
    sender_uid: i64,
    require_network: bool,
) -> bool {
    if require_network && !st.lobby_network_connected.contains(&lid) {
        return false;
    }
    st.lobbies
        .get(&lid)
        .is_some_and(|l| l.connected && l.members.contains(&sender_uid))
}

pub(crate) fn handle_lan_event(
    st: &mut State,
    ev: Event,
    pending_accept: &mut Vec<(PeerId, String)>,
) {
    let event_data = st.event_data;
    match ev {
        Event::PeerJoined(_) | Event::PeerLeft(_) => {
            st.refresh_relationships();
            let rel_events = st.relationship_events();
            st.push_cb(move || {
                if let Some(f) = rel_events.and_then(|e| e.on_refresh) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void) };
                }
            });
        }
        Event::PresenceChanged(peer) => handle_presence_changed(st, peer),
        Event::SearchDone { search, results } => handle_search_done(st, search, results),
        Event::JoinDone { lobby, result } => handle_join_done(st, lobby, result),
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
            let lan_id = local.lan_id.clone();
            st.insert_lobby(lid, local);
            st.insert_lobby_map(lan_id, lid);
            let lobby_events = st.lobby_events();
            st.push_cb(move || {
                if let Some(f) = lobby_events.and_then(|e| e.on_lobby_update) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void, lid) };
                }
            });
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => handle_member_status(st, lobby, member, status),
        Event::MemberUpdated { lobby, member } => {
            let lan_ref = lan();
            let lan_lobby = lan_ref.and_then(|ln| ln.lobby(&lobby));
            let known_discord = st.lan_to_discord_lobby.contains_key(&lobby);
            let is_discord_ns = lan_lobby.as_ref().is_some_and(|l| l.namespace == NS);
            if !known_discord && !is_discord_ns {
                return;
            }
            let lid = st
                .lan_to_discord_lobby
                .get(&lobby)
                .copied()
                .unwrap_or_else(|| discord_lobby_id(&lobby));
            let uid = discord_user_id(member);
            if let Some(l) = lan_lobby
                && l.namespace == NS
            {
                let local = LocalLobby::from_lan_lobby(&l, true, lan_ref);
                let local_id = local.id;
                let lan_id = local.lan_id.clone();
                st.insert_lobby(local_id, local);
                st.insert_lobby_map(lan_id, local_id);
            }
            let lobby_events = st.lobby_events();
            st.push_cb(move || {
                if let Some(f) = lobby_events.and_then(|e| e.on_member_update) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void, lid, uid) };
                }
            });
        }
        Event::Invite {
            from,
            connect,
            lobby,
        } => handle_invite(st, from, connect, lobby),
        Event::ChanRequest { peer, socket } => {
            if socket == SOCK_LOBBY_CHAT || socket == SOCK_LOBBY_NET || socket == SOCK_NET {
                pending_accept.push((peer, socket));
            }
        }
        Event::ChanOpen { .. } | Event::ChanClosed { .. } => {}
    }
}

fn handle_presence_changed(st: &mut State, peer: PeerId) {
    let event_data = st.event_data;
    st.refresh_relationships();
    let uid = discord_user_id(peer);
    let rel = st.relationships.iter().find(|r| r.user_id == uid).cloned();
    let rel_events = st.relationship_events();
    let version = st.version;
    let app_id = st.client_id;
    if let Some(rel) = rel {
        st.push_cb(move || {
            if let Some(f) = rel_events.and_then(|e| e.on_relationship_update) {
                if version >= DISCORD_VERSION_3 {
                    let mut c = rel.to_v3(app_id);
                    // SAFETY: `c` matches the v3 layout expected by the game callback.
                    unsafe {
                        f(
                            event_data as *mut c_void,
                            (&mut c as *mut abi::DiscordRelationshipV3).cast(),
                        );
                    };
                } else {
                    let mut c = rel.to_v2(app_id);
                    // SAFETY: `c` matches the v2 layout expected by the game callback.
                    unsafe {
                        f(
                            event_data as *mut c_void,
                            (&mut c as *mut abi::DiscordRelationshipV2).cast(),
                        );
                    };
                }
            }
        });
    }
}

fn handle_search_done(st: &mut State, search: u64, results: Vec<Lobby>) {
    let Some(pending) = st.pending_searches.remove(&search) else {
        return;
    };
    st.order.pending_searches.retain(|&id| id != search);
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
        let id = local.id;
        let lan_id = local.lan_id.clone();
        // Preserve `connected: true` if we're already in this lobby.
        if let Some(existing) = st.lobbies.get(&id)
            && existing.connected
        {
            st.insert_lobby_map(lan_id, id);
            ids.push(id);
            continue;
        }
        st.insert_lobby(id, local);
        if st.lobbies.contains_key(&id) {
            st.insert_lobby_map(lan_id, id);
            ids.push(id);
        }
    }
    st.search_results = ids;
    let cb_data = pending.callback_data;
    let cb = pending.callback;
    st.push_cb(move || {
        if let Some(f) = cb {
            // SAFETY: Callback pointer and `cb_data` come from the game's search request.
            unsafe { f(cb_data as *mut c_void, DISCORD_RESULT_OK) };
        }
    });
}

fn handle_join_done(st: &mut State, lobby: String, result: JoinResult) {
    let Some(waiters) = st.pending_joins.remove(&lobby) else {
        return;
    };
    st.order.pending_joins.retain(|k| k != &lobby);
    let lan_ref = lan();
    let (code, c_lobby) = match result {
        JoinResult::Ok => {
            if let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby)) {
                let local = LocalLobby::from_lan_lobby(&l, true, lan_ref);
                let c = local.to_c();
                let local_id = local.id;
                let lan_id = local.lan_id.clone();
                st.insert_lobby(local_id, local);
                st.insert_lobby_map(lan_id, local_id);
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
                // SAFETY: `l` lives for the duration of the callback call.
                unsafe { f(data as *mut c_void, code, &mut l) };
            }
        });
    }
}

fn handle_member_status(st: &mut State, lobby: String, member: PeerId, status: MemberStatus) {
    let event_data = st.event_data;
    let lan_ref = lan();
    let lan_lobby = lan_ref.and_then(|ln| ln.lobby(&lobby));
    let known_discord = st.lan_to_discord_lobby.contains_key(&lobby);
    let is_discord_ns = lan_lobby.as_ref().is_some_and(|l| l.namespace == NS);
    if !known_discord && !is_discord_ns {
        return;
    }
    let mut lid = st
        .lan_to_discord_lobby
        .get(&lobby)
        .copied()
        .unwrap_or_else(|| discord_lobby_id(&lobby));
    let uid = discord_user_id(member);
    if let Some(l) = &lan_lobby
        && l.namespace == NS
    {
        let local = LocalLobby::from_lan_lobby(l, true, lan_ref);
        lid = local.id;
        let lan_id = local.lan_id.clone();
        st.insert_lobby(lid, local);
        st.insert_lobby_map(lan_id, lid);
    }
    let lobby_events = st.lobby_events();
    match status {
        MemberStatus::Joined => {
            st.push_cb(move || {
                if let Some(f) = lobby_events.and_then(|e| e.on_member_connect) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void, lid, uid) };
                }
            });
        }
        MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
            let is_self = lan_ref.map_or_else(|| uid == my_user_id(), |l| l.me() == member);
            let still_in_lobby = lan_lobby
                .as_ref()
                .is_some_and(|l| l.members.iter().any(|m| m.id == member));
            if is_self && !still_in_lobby {
                if let Some(local) = st.lobbies.get_mut(&lid) {
                    local.connected = false;
                    local.members.retain(|&m| m != uid);
                    local.member_names.remove(&uid);
                    local.member_metadata.remove(&uid);
                }
                st.lobby_network_connected.remove(&lid);
                st.order.lobby_network_connected.retain(|&id| id != lid);
                st.lobby_channels.retain(|&(id, _), _| id != lid);
                st.order.lobby_channels.retain(|&(id, _)| id != lid);
            } else if !is_self
                && lan_lobby.is_none()
                && let Some(local) = st.lobbies.get_mut(&lid)
            {
                local.members.retain(|&m| m != uid);
                local.member_names.remove(&uid);
                local.member_metadata.remove(&uid);
            }
            st.push_cb(move || {
                if let Some(f) = lobby_events.and_then(|e| e.on_member_disconnect) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void, lid, uid) };
                }
            });
        }
        MemberStatus::Closed => {
            st.lobbies.remove(&lid);
            st.order.lobbies.retain(|&id| id != lid);
            st.lan_to_discord_lobby.remove(&lobby);
            st.order.lan_to_discord_lobby.retain(|k| k != &lobby);
            st.lobby_network_connected.remove(&lid);
            st.order.lobby_network_connected.retain(|&id| id != lid);
            st.lobby_channels.retain(|&(id, _), _| id != lid);
            st.order.lobby_channels.retain(|&(id, _)| id != lid);
            st.push_cb(move || {
                if let Some(f) = lobby_events.and_then(|e| e.on_lobby_delete) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void, lid, 0) };
                }
            });
        }
        MemberStatus::Promoted => {
            st.push_cb(move || {
                if let Some(f) = lobby_events.and_then(|e| e.on_lobby_update) {
                    // SAFETY: Callback pointer and `event_data` come from the game's create params.
                    unsafe { f(event_data as *mut c_void, lid) };
                }
            });
        }
    }
}

fn handle_invite(st: &mut State, from: PeerId, connect: String, lobby: Option<Lobby>) {
    let event_data = st.event_data;
    if lobby.as_ref().is_some_and(|l| l.namespace != NS) {
        return;
    }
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
    st.insert_id(sender_uid, from);
    st.insert_pending_invite(sender_uid, secret.clone());

    let act_events = st.activity_events();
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
        let Some(tbl) = act_events else {
            return;
        };
        if deliver_received && let Some(on_inv) = tbl.on_activity_invite {
            let mut user = make_user(sender_uid, &sender_name);
            if version >= DISCORD_VERSION_3 {
                let mut c = act.to_v3(app_id);
                // SAFETY: `user` and `c` (v3 layout) live for the duration of the callback call.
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
                // SAFETY: `user` and `c` (v2 layout) live for the duration of the callback call.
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
            // SAFETY: Callback receives valid `event_data` and NUL-terminated secret string.
            unsafe { on_join(event_data as *mut c_void, c.as_ptr()) };
        }
    });
}

/// Our published Discord activity join secret, if any (for PeerParty overlay invites).
pub fn my_connect() -> Option<String> {
    let state = active_state()?;
    let st = lock_sdk(&state, "discord.connect");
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
    let Some(state) = active_state() else {
        return false;
    };
    let st = lock_sdk(&state, "discord.joins");
    st.activity_events()
        .is_some_and(|tbl| tbl.on_activity_join.is_some() || tbl.on_activity_invite.is_some())
}

/// Called by PeerParty's overlay when visibility changes; forwards as `IDiscordOverlayEvents::on_toggle`.
pub fn overlay_changed(visible: bool) {
    OVERLAY_VISIBLE.store(visible, Ordering::Release);
    let Some(state) = active_state() else {
        return;
    };
    let mut st = lock_sdk(&state, "discord.overlay");
    let ov_cached = st.overlay_events;
    let ov_ptr = st.overlay_events_ptr;
    if ov_cached.is_none() && ov_ptr == 0 {
        return;
    }
    let event_data = st.event_data;
    let locked = !visible;
    st.push_cb(move || {
        // Resolve on the game thread in `run_callbacks` rather than on the overlay thread
        // to avoid racing with post-`DiscordCreate` writes or clears to the caller's table.
        if let Some(on_toggle) = State::resolve_events(ov_cached, ov_ptr).and_then(|e| e.on_toggle)
        {
            // SAFETY: Callback pointer and `event_data` come from the game's create params.
            unsafe { on_toggle(event_data as *mut c_void, locked) };
        }
    });
}
