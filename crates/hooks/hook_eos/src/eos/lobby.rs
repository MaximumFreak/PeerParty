//! EOS Lobby, LobbySearch, LobbyDetails and LobbyModification on the LAN core's lobbies
//! (namespace "eos.lobby").
//!
//! Handles are PeerParty objects: a details handle is a snapshot of one lobby, a search
//! handle holds a query and its results, a modification handle is an edited copy of a
//! lobby plus the caller's member changes, applied by UpdateLobby.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_char;
use std::sync::LazyLock;

use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, LobbyError, MemberStatus, Permission, Value,
};

use super::abi::{self, result::*};
use super::ids::{self, intern, text};
use super::shared_handles::{
    AttrCopy, InviteQueue, NotifyRegistry, SearchStore, eos_fn, eos_notify_pair, eos_release,
};
use super::{Kind, call, for_each_listener, lan, later, later_after, release, trace};

#[path = "lobby_mod_search.rs"]
mod mod_search;

pub(crate) use mod_search::has_rtc_room;
use mod_search::{
    FLAG_PRESENCE, FLAG_REJOIN, FLAG_RTC, copy_by_invite, copy_by_ui_event, copy_details_handle,
    create_search, details_attr_by_index, details_attr_by_key, details_attr_count,
    details_copy_info, details_member_attr_by_index, details_member_attr_by_key,
    details_member_attr_count, details_member_by_index, details_member_count, details_member_info,
    details_owner, invite_count, invite_id_by_index, mod_add_attribute, mod_add_member_attribute,
    mod_ignore, mod_remove_attribute, mod_remove_member_attribute, mod_set_bucket, mod_set_invites,
    mod_set_max_members, mod_set_permission, reject_invite, search_copy_result, search_count,
    search_find, search_remove_parameter, search_set_lobby_id, search_set_max,
    search_set_parameter, search_set_target, send_invite, update_lobby, update_lobby_modification,
};

pub(super) const NS: &str = "eos.lobby";

/// How long a join takes to report back. A LAN join finishes in a few milliseconds; games
/// tuned to Epic's servers can show a "connecting" screen and then check whether it has
/// finished fading in before they hide it; such a screen sticks when the whole join beats
/// the fade.
pub(super) const JOIN_LATENCY: std::time::Duration = std::time::Duration::from_millis(1000);

struct ModObj {
    lobby_id: String,
    edited: Lobby,
    lobby_changed: bool,
    member_set: Vec<Attr>,
    member_remove: Vec<String>,
}

type PendingDelivery = (String, bool, Vec<(usize, usize)>);

#[derive(Default)]
struct Handles {
    details: HashMap<usize, Box<Lobby>>,
    details_order: VecDeque<usize>,
    search: SearchStore<()>,
    mods: HashMap<usize, Box<ModObj>>,
    mods_order: VecDeque<usize>,
    /// Lobby id -> (callback, client data) of each JoinLobby / JoinLobbyById waiting on
    /// the join in flight (a game may ask twice; every call is answered).
    joins: HashMap<String, Vec<(usize, usize)>>,
    joins_order: VecDeque<String>,
    /// Join answers already received from the LAN and waiting out JOIN_LATENCY before
    /// firing, keyed by a monotonic token so LeaveLobby/DestroyLobby can still cancel
    /// them and prevent a stale timer from firing SUCCESS or draining a newer join's
    /// held events.
    next_delivery: u64,
    delivering: HashMap<u64, PendingDelivery>,
    /// Lobby id -> its notifications (updates, member changes) held back while its join
    /// is in flight or its answer waits out JOIN_LATENCY: a game hears of the lobby
    /// only once its join has been answered, as from Epic.
    held: HashMap<String, VecDeque<Event>>,
    held_order: VecDeque<String>,
    invites: InviteQueue,
}

static H: LazyLock<Mutex<Handles>> =
    LazyLock::new(|| Mutex::new("eos.lobby.h", Default::default()));

pub fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_Lobby_CreateLobby" => create_lobby as *const () as usize,
        "EOS_Lobby_DestroyLobby" => destroy_lobby as *const () as usize,
        "EOS_Lobby_JoinLobby" => join_lobby as *const () as usize,
        "EOS_Lobby_JoinLobbyById" => join_lobby_by_id as *const () as usize,
        "EOS_Lobby_LeaveLobby" => leave_lobby as *const () as usize,
        "EOS_Lobby_UpdateLobbyModification" => update_lobby_modification as *const () as usize,
        "EOS_Lobby_UpdateLobby" => update_lobby as *const () as usize,
        "EOS_Lobby_PromoteMember" => promote_member as *const () as usize,
        "EOS_Lobby_KickMember" => kick_member as *const () as usize,
        "EOS_Lobby_HardMuteMember" => hard_mute_member as *const () as usize,
        "EOS_Lobby_GetConnectString" => get_connect_string as *const () as usize,
        "EOS_Lobby_ParseConnectString" => parse_connect_string as *const () as usize,
        "EOS_Lobby_CreateLobbySearch" => create_search as *const () as usize,
        "EOS_Lobby_CopyLobbyDetailsHandle" => copy_details_handle as *const () as usize,
        "EOS_Lobby_QueryInvites" => query_invites as *const () as usize,
        "EOS_Lobby_Attribute_Release" => free as *const () as usize,
        "EOS_Lobby_AddNotifyLobbyUpdateReceived" => notify_update as *const () as usize,
        "EOS_Lobby_AddNotifyLobbyMemberUpdateReceived" => {
            notify_member_update as *const () as usize
        }
        "EOS_Lobby_AddNotifyLobbyMemberStatusReceived" => {
            notify_member_status as *const () as usize
        }
        "EOS_Lobby_AddNotifyLobbyInviteReceived" => notify_invite_received as *const () as usize,
        "EOS_Lobby_AddNotifyLobbyInviteAccepted" => notify_invite_accepted as *const () as usize,
        "EOS_Lobby_AddNotifyJoinLobbyAccepted" => notify_join_accepted as *const () as usize,
        "EOS_Lobby_SendInvite" => send_invite as *const () as usize,
        "EOS_Lobby_RejectInvite" => reject_invite as *const () as usize,
        "EOS_Lobby_GetInviteCount" => invite_count as *const () as usize,
        "EOS_Lobby_GetInviteIdByIndex" => invite_id_by_index as *const () as usize,
        "EOS_Lobby_CopyLobbyDetailsHandleByInviteId" => copy_by_invite as *const () as usize,
        "EOS_Lobby_CopyLobbyDetailsHandleByUiEventId" => copy_by_ui_event as *const () as usize,
        "EOS_Lobby_AddNotifyLobbyInviteRejected"
        | "EOS_Lobby_AddNotifySendLobbyNativeInviteRequested"
        | "EOS_Lobby_AddNotifyLeaveLobbyRequested" => notify_never as *const () as usize,
        n if n.starts_with("EOS_Lobby_RemoveNotify") => remove_notify as *const () as usize,

        "EOS_LobbyModification_SetBucketId" => mod_set_bucket as *const () as usize,
        "EOS_LobbyModification_SetPermissionLevel" => mod_set_permission as *const () as usize,
        "EOS_LobbyModification_SetMaxMembers" => mod_set_max_members as *const () as usize,
        "EOS_LobbyModification_SetInvitesAllowed" => mod_set_invites as *const () as usize,
        "EOS_LobbyModification_SetAllowedPlatformIds" => mod_ignore as *const () as usize,
        "EOS_LobbyModification_AddAttribute" => mod_add_attribute as *const () as usize,
        "EOS_LobbyModification_RemoveAttribute" => mod_remove_attribute as *const () as usize,
        "EOS_LobbyModification_AddMemberAttribute" => {
            mod_add_member_attribute as *const () as usize
        }
        "EOS_LobbyModification_RemoveMemberAttribute" => {
            mod_remove_member_attribute as *const () as usize
        }
        "EOS_LobbyModification_Release" => mod_release as *const () as usize,

        "EOS_LobbySearch_Find" => search_find as *const () as usize,
        "EOS_LobbySearch_SetLobbyId" => search_set_lobby_id as *const () as usize,
        "EOS_LobbySearch_SetTargetUserId" => search_set_target as *const () as usize,
        "EOS_LobbySearch_SetParameter" => search_set_parameter as *const () as usize,
        "EOS_LobbySearch_RemoveParameter" => search_remove_parameter as *const () as usize,
        "EOS_LobbySearch_SetMaxResults" => search_set_max as *const () as usize,
        "EOS_LobbySearch_GetSearchResultCount" => search_count as *const () as usize,
        "EOS_LobbySearch_CopySearchResultByIndex" => search_copy_result as *const () as usize,
        "EOS_LobbySearch_Release" => search_release as *const () as usize,

        "EOS_LobbyDetails_GetLobbyOwner" => details_owner as *const () as usize,
        "EOS_LobbyDetails_CopyInfo" => details_copy_info as *const () as usize,
        "EOS_LobbyDetails_GetAttributeCount" => details_attr_count as *const () as usize,
        "EOS_LobbyDetails_CopyAttributeByIndex" => details_attr_by_index as *const () as usize,
        "EOS_LobbyDetails_CopyAttributeByKey" => details_attr_by_key as *const () as usize,
        "EOS_LobbyDetails_GetMemberCount" => details_member_count as *const () as usize,
        "EOS_LobbyDetails_GetMemberByIndex" => details_member_by_index as *const () as usize,
        "EOS_LobbyDetails_GetMemberAttributeCount" => {
            details_member_attr_count as *const () as usize
        }
        "EOS_LobbyDetails_CopyMemberAttributeByIndex" => {
            details_member_attr_by_index as *const () as usize
        }
        "EOS_LobbyDetails_CopyMemberAttributeByKey" => {
            details_member_attr_by_key as *const () as usize
        }
        "EOS_LobbyDetails_CopyMemberInfo" => details_member_info as *const () as usize,
        "EOS_LobbyDetails_Release" => details_release as *const () as usize,
        "EOS_LobbyDetails_Info_Release" | "EOS_LobbyDetails_MemberInfo_Release" => {
            free as *const () as usize
        }
        _ => return None,
    })
}

// ---- attributes & error mapping ----

fn hand_out_attr(a: &Attr) -> usize {
    AttrCopy::hand_out(a, if a.public { 0 } else { 1 })
}

fn join_result(r: JoinResult) -> i32 {
    match r {
        JoinResult::Ok => SUCCESS,
        JoinResult::Full => LOBBY_TOO_MANY_PLAYERS,
        JoinResult::NotFound => NOT_FOUND,
        JoinResult::NotAllowed | JoinResult::WrongSecret => LOBBY_NOT_ALLOWED,
        JoinResult::TimedOut => TIMED_OUT,
    }
}

fn lobby_error(e: LobbyError) -> i32 {
    match e {
        LobbyError::NotFound | LobbyError::NotMember | LobbyError::OwnerUnknown => NOT_FOUND,
        LobbyError::AlreadyIn => LOBBY_PRESENCE_LOBBY_EXISTS,
        LobbyError::NotOwner => LOBBY_NOT_OWNER,
    }
}

/// Completes `{ResultCode, ClientData, LobbyId}` on the next tick.
fn complete(cb: usize, cd: usize, result: i32, lobby_id: &str) {
    let id = intern(lobby_id) as usize;
    later(move || {
        let info = abi::CompletionId {
            ResultCode: result,
            ClientData: cd,
            Id: id,
        };
        // SAFETY: `cb` is the game-supplied EOS completion callback accepting `*const CompletionId`.
        unsafe { call(cb, &info) };
    });
}

// ---- lifecycle ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_lobby(
        _h: usize,
        o: *const abi::CreateLobbyOptions,
        cd: usize,
        cb: usize,
    ) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        }
        let Some(lan) = lan() else {
            return complete(cb, cd, NO_CONNECTION, "");
        };
        // SAFETY: `o` is checked non-null above; `ApiVersion`, `MaxLobbyMembers`, and
        // `PermissionLevel` are present in all versions of `CreateLobbyOptions`.
        let (v, max_members, perm_raw) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).MaxLobbyMembers).read(),
                std::ptr::addr_of!((*o).PermissionLevel).read(),
            )
        };
        let Some(permission) = u8::try_from(perm_raw).ok().and_then(Permission::from_u8) else {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        };
        let mut spec = Lobby::new(NS);
        spec.max_members = max_members.clamp(1, 256);
        spec.permission = permission;
        spec.allow_invites = v < abi::CREATELOBBY_ALLOW_INVITES
            // SAFETY: `v >= CREATELOBBY_ALLOW_INVITES` guarantees `bAllowInvites` is in bounds.
            || unsafe { std::ptr::addr_of!((*o).bAllowInvites).read() } != 0;
        if v >= abi::CREATELOBBY_BUCKET {
            // SAFETY: `v >= CREATELOBBY_BUCKET` guarantees `BucketId` is in bounds.
            let bucket_ptr = unsafe { std::ptr::addr_of!((*o).BucketId).read() };
            // SAFETY: `text` handles null and expects a NUL-terminated C string when non-null.
            spec.bucket = unsafe { text(bucket_ptr) }.unwrap_or_default();
        }
        spec.host_migration = v < abi::CREATELOBBY_DISABLE_MIGRATION
            // SAFETY: `v >= CREATELOBBY_DISABLE_MIGRATION` guarantees `bDisableHostMigration` is in bounds.
            || unsafe { std::ptr::addr_of!((*o).bDisableHostMigration).read() } == 0;
        if v >= abi::CREATELOBBY_LOBBY_ID {
            // SAFETY: `v >= CREATELOBBY_LOBBY_ID` guarantees `LobbyId` is in bounds.
            let lobby_id_ptr = unsafe { std::ptr::addr_of!((*o).LobbyId).read() };
            // SAFETY: `text` handles null and expects a NUL-terminated C string when non-null.
            spec.id = unsafe { text(lobby_id_ptr) }.unwrap_or_default();
        }
        spec.join_by_id = v >= abi::CREATELOBBY_JOIN_BY_ID
            // SAFETY: `v >= CREATELOBBY_JOIN_BY_ID` guarantees `bEnableJoinById` is in bounds.
            && unsafe { std::ptr::addr_of!((*o).bEnableJoinById).read() } != 0;
        // bEnableRTCRoom and LocalRTCOptions follow bDisableHostMigration (eos_lobby_types.h),
        // one version on: in an older struct they'd be read from past its end.
        let rtc = v >= abi::CREATELOBBY_RTC
            // SAFETY: `v >= CREATELOBBY_RTC` guarantees `bEnableRTCRoom` is in bounds.
            && unsafe { std::ptr::addr_of!((*o).bEnableRTCRoom).read() } != 0;
        let rtc_options = if rtc {
            // SAFETY: `rtc` implies `v >= CREATELOBBY_RTC`, so `LocalRTCOptions` is in bounds.
            unsafe { std::ptr::addr_of!((*o).LocalRTCOptions).read() }
        } else {
            0
        };
        // What LobbyDetails_CopyInfo says back, on every member's PC: kept with the lobby.
        let presence = v >= abi::CREATELOBBY_PRESENCE
            // SAFETY: `v >= CREATELOBBY_PRESENCE` guarantees `bPresenceEnabled` is in bounds.
            && unsafe { std::ptr::addr_of!((*o).bPresenceEnabled).read() } != 0;
        let rejoin = v >= abi::CREATELOBBY_JOIN_BY_ID
            // SAFETY: `v >= CREATELOBBY_JOIN_BY_ID` guarantees `bRejoinAfterKickRequiresInvite` is in bounds.
            && unsafe { std::ptr::addr_of!((*o).bRejoinAfterKickRequiresInvite).read() } != 0;
        for (key, on) in [(FLAG_PRESENCE, presence), (FLAG_RTC, rtc), (FLAG_REJOIN, rejoin)] {
            if on {
                peerparty_core::set_attr(&mut spec.attrs, Attr { key: key.into(), value: Value::Bool(true), public: true });
            }
        }
        match lan.create_lobby(spec) {
            Ok(l) => {
                if rtc {
                    super::rtc::lobby_voice();
                    super::rtc::lobby_voice_for(&l.id, rtc_options);
                }
                trace("EOS_Lobby_CreateLobby", || format!("v={v} id={} bucket={} max={}", l.id, l.bucket, l.max_members));
                complete(cb, cd, SUCCESS, &l.id)
            }
            Err(e) => complete(cb, cd, lobby_error(e), ""),
        }
    }
}

/// A join in flight (or waiting out JOIN_LATENCY) that the game gave up on (it left,
/// or destroyed, the lobby first): its calls are answered here, and nothing is held for it.
fn drop_join(id: &str) {
    let waiting = {
        let mut h = super::lock_sdk(&H, "eos.lobby.h");
        h.held.remove(id);
        h.held_order.retain(|k| k != id);
        let mut waiting = h.joins.remove(id).unwrap_or_default();
        h.joins_order.retain(|k| k != id);
        h.delivering.retain(|_, (lobby, _, w)| {
            if lobby == id {
                waiting.append(w);
                false
            } else {
                true
            }
        });
        waiting
    };
    for (cb, cd) in waiting {
        complete(cb, cd, NOT_FOUND, id);
    }
}

/// Starts a join (`start`), or adds the call to the one already in flight (or waiting
/// out JOIN_LATENCY after succeeding) for `id`.
fn begin_join(id: String, cb: usize, cd: usize, start: impl FnOnce() -> Result<(), LobbyError>) {
    {
        let mut h = super::lock_sdk(&H, "eos.lobby.h");
        if let Some(waiting) = h.joins.get_mut(&id) {
            waiting.push((cb, cd));
            return;
        }
        if let Some((_, _, waiting)) = h.delivering.values_mut().find(|(l, ok, _)| *ok && l == &id)
        {
            waiting.push((cb, cd));
            return;
        }
    }
    let err = match start() {
        Ok(()) => {
            const MAX_JOINS: usize = 128;
            let evicted_cbs = {
                let mut h = super::lock_sdk(&H, "eos.lobby.h");
                let h = &mut *h;
                if let Some(waiting) = h.joins.get_mut(&id) {
                    waiting.push((cb, cd));
                    return;
                }
                let mut evicted_cbs = Vec::new();
                if h.joins.len() >= MAX_JOINS && !h.joins.contains_key(&id) {
                    while let Some(oldest) = h.joins_order.pop_front() {
                        if let Some(cbs) = h.joins.remove(&oldest) {
                            for (ecb, ecd) in cbs {
                                evicted_cbs.push((oldest.clone(), ecb, ecd));
                            }
                            h.held.remove(&oldest);
                            h.held_order.retain(|k| k != &oldest);
                            break;
                        }
                    }
                }
                if let Some(evicted) = crate::eos::shared_handles::fifo_evict_if_full(
                    &mut h.held,
                    &mut h.held_order,
                    &id,
                    MAX_JOINS,
                ) {
                    if let Some(cbs) = h.joins.remove(&evicted) {
                        for (ecb, ecd) in cbs {
                            evicted_cbs.push((evicted.clone(), ecb, ecd));
                        }
                    }
                    h.joins_order.retain(|k| k != &evicted);
                }
                let is_new_join = !h.joins.contains_key(&id);
                h.joins.entry(id.clone()).or_default().push((cb, cd));
                if is_new_join {
                    h.joins_order.push_back(id.clone());
                }
                let is_new_held = !h.held.contains_key(&id);
                h.held.entry(id.clone()).or_default();
                if is_new_held {
                    h.held_order.push_back(id);
                }
                evicted_cbs
            };
            for (evicted_id, ecb, ecd) in evicted_cbs {
                complete(ecb, ecd, LIMIT_EXCEEDED, &evicted_id);
            }
            return;
        }
        Err(e) => e,
    };
    complete(cb, cd, lobby_error(err), &id);
}

/// Executes a lobby member action (promote/kick) and completes the callback.
///
/// # Safety
/// If `o` is non-null, it must point to a valid `abi::MemberActionOptions` whose `LobbyId`
/// is null or a valid NUL-terminated C string.
unsafe fn member_action(
    o: *const abi::MemberActionOptions,
    cd: usize,
    cb: usize,
    act: fn(&Lan, &str, peerparty_core::PeerId) -> Result<(), LobbyError>,
) {
    let (id, target) = if o.is_null() {
        (String::new(), None)
    } else {
        // SAFETY: `o` is checked non-null above; caller guarantees valid `MemberActionOptions`.
        unsafe {
            (
                text((*o).LobbyId).unwrap_or_default(),
                ids::peer_of_puid((*o).TargetUserId),
            )
        }
    };
    let r = match (lan(), target) {
        (Some(l), Some(t)) => act(l, &id, t),
        _ => Err(LobbyError::NotMember),
    };
    complete(cb, cd, r.map_or_else(lobby_error, |_| SUCCESS), &id);
}

eos_fn! {
    destroy_lobby(_h: usize, o: *const abi::LobbyIdOptions, cd: usize, cb: usize) => {
        // SAFETY: `o` is checked non-null before reading `LobbyId` as an optional C string.
        let id = (!o.is_null()).then(|| unsafe { text((*o).LobbyId) }).flatten().unwrap_or_default();
        let r = lan().map_or(Err(LobbyError::NotFound), |l| l.destroy(&id));
        drop_join(&id);
        complete(cb, cd, r.map_or_else(lobby_error, |_| SUCCESS), &id);
    };
    leave_lobby(_h: usize, o: *const abi::LobbyIdOptions, cd: usize, cb: usize) => {
        // SAFETY: `o` is checked non-null before reading `LobbyId` as an optional C string.
        let id = (!o.is_null()).then(|| unsafe { text((*o).LobbyId) }).flatten().unwrap_or_default();
        let r = lan().map_or(Err(LobbyError::NotFound), |l| l.leave(&id));
        trace("EOS_Lobby_LeaveLobby", || format!("{id} -> {r:?}"));
        drop_join(&id);
        complete(cb, cd, r.map_or_else(lobby_error, |_| SUCCESS), &id);
    };
    join_lobby(_h: usize, o: *const abi::JoinLobbyOptions, cd: usize, cb: usize) => {
        let target = (!o.is_null())
            .then(|| {
                super::lock_sdk(&H, "eos.lobby.h")
                    .details
                    // SAFETY: `o` is checked non-null above.
                    .get(&unsafe { (*o).LobbyDetailsHandle })
                    .map(|l| (**l).clone())
            })
            .flatten();
        let Some(target) = target else {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        };
        let Some(lan) = lan() else {
            return complete(cb, cd, NO_CONNECTION, &target.id);
        };
        trace("EOS_Lobby_JoinLobby", || format!("{} owner={}", target.id, target.owner));
        let id = target.id.clone();
        begin_join(id, cb, cd, || lan.join(&target));
    };
    join_lobby_by_id(_h: usize, o: *const abi::JoinLobbyByIdOptions, cd: usize, cb: usize) => {
        let id = (!o.is_null())
            // SAFETY: `o` is checked non-null above; `LobbyId` is read as an optional C string.
            .then(|| unsafe { text((*o).LobbyId) })
            .flatten()
            .filter(|s| !s.is_empty());
        let Some(id) = id else {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        };
        let Some(lan) = lan() else {
            return complete(cb, cd, NO_CONNECTION, &id);
        };
        begin_join(id.clone(), cb, cd, || lan.join_by_id(NS, &id));
    };
    promote_member(_h: usize, o: *const abi::MemberActionOptions, cd: usize, cb: usize) => {
        // SAFETY: `member_action` handles null `o` and forwards valid EOS options.
        unsafe { member_action(o, cd, cb, |l, id, t| l.promote(id, t)) }
    };
    kick_member(_h: usize, o: *const abi::MemberActionOptions, cd: usize, cb: usize) => {
        // SAFETY: `member_action` handles null `o` and forwards valid EOS options.
        unsafe { member_action(o, cd, cb, |l, id, t| l.kick(id, t)) }
    };
    hard_mute_member(_h: usize, o: *const abi::LobbyHardMuteMemberOptions, cd: usize, cb: usize) => {
        let (id, target) = if o.is_null() {
            (String::new(), 0)
        } else {
            // SAFETY: `o` is checked non-null above; `LobbyId` is read as an optional C string.
            unsafe {
                (
                    text((*o).LobbyId).unwrap_or_default(),
                    (*o).TargetUserId,
                )
            }
        };
        let r = if o.is_null() || id.is_empty() || ids::peer_of_puid(target).is_none() {
            INVALID_PARAMETERS
        } else if lan().is_some_and(|l| l.lobby(&id).is_some()) {
            SUCCESS
        } else {
            NOT_FOUND
        };
        let id_c = std::ffi::CString::new(id).unwrap_or_default();
        later(move || {
            let info = abi::LobbyHardMuteMemberInfo {
                ResultCode: r,
                ClientData: cd,
                LobbyId: id_c.as_ptr(),
                TargetUserId: target,
            };
            // SAFETY: `cb` is the game-supplied EOS completion callback for `hard_mute_member`.
            unsafe { call(cb, &info) };
        });
    };
    query_invites(_h: usize, o: *const abi::LocalUserOptions, cd: usize, cb: usize) => {
        // SAFETY: `o` is checked non-null above.
        let local = if o.is_null() { 0 } else { unsafe { (*o).LocalUserId } };
        NotifyRegistry::complete_local_user(cb, cd, local);
    };
}

const CONNECT_STRING_PREFIX: &str = "peerparty:lobby:";

fn parse_connect_lobby_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let id = trimmed
        .strip_prefix(CONNECT_STRING_PREFIX)
        .unwrap_or(trimmed);
    (!id.is_empty()).then_some(id)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_connect_string(
        _h: usize,
        o: *const abi::LobbyIdOptions,
        out: *mut c_char,
        len: *mut u32,
    ) -> i32 {
        if o.is_null() || len.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is checked non-null above; `LobbyId` is read as an optional C string.
        let Some(id) = (unsafe { text((*o).LobbyId) }).filter(|s| !s.is_empty()) else {
            return INVALID_PARAMETERS;
        };
        if !lan().is_some_and(|l| l.lobby(&id).is_some()) {
            return NOT_FOUND;
        }
        let connect = format!("{CONNECT_STRING_PREFIX}{id}");
        // SAFETY: `len` is checked non-null; `ids::copy_cstr_u32` checks `out` and capacity.
        unsafe { ids::copy_cstr_u32(&connect, out, len) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn parse_connect_string(
        _h: usize,
        o: *const abi::LobbyParseConnectStringOptions,
        out: *mut c_char,
        len: *mut u32,
    ) -> i32 {
        if o.is_null() || len.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is checked non-null above; `ConnectString` is read as an optional C string.
        let Some(raw) = (unsafe { text((*o).ConnectString) }) else {
            return INVALID_PARAMETERS;
        };
        let Some(id) = parse_connect_lobby_id(&raw) else {
            return INVALID_PARAMETERS;
        };
        // SAFETY: `len` is checked non-null; `ids::copy_cstr_u32` checks `out` and capacity.
        unsafe { ids::copy_cstr_u32(id, out, len) }
    }
}

// ---- notifications ----

eos_notify_pair! {
    remove: remove_notify;
    notify_update => Kind::LobbyUpdate,
    notify_member_update => Kind::LobbyMemberUpdate,
    notify_member_status => Kind::LobbyMemberStatus,
    notify_invite_received => Kind::LobbyInviteReceived,
    notify_invite_accepted => Kind::LobbyInviteAccepted,
    notify_join_accepted => Kind::JoinLobbyAccepted,
    notify_never => Kind::Never,
}

eos_release! {
    free(p) => release(p);
    mod_release(h) => {
        let mut st = super::lock_sdk(&H, "eos.lobby.h");
        if st.mods.remove(&h).is_some() {
            st.mods_order.retain(|&x| x != h);
        }
    };
    search_release(h) => { super::lock_sdk(&H, "eos.lobby.h").search.release(h); };
    details_release(h) => {
        let mut st = super::lock_sdk(&H, "eos.lobby.h");
        if st.details.remove(&h).is_some() {
            st.details_order.retain(|&x| x != h);
        }
    };
}

/// Lobby events for another front end's lobbies (Steam's are "steam:<id>").
fn not_ours(ev: &Event) -> bool {
    match ev {
        Event::JoinDone { lobby, .. }
        | Event::LobbyUpdated { lobby }
        | Event::MemberUpdated { lobby, .. }
        | Event::MemberStatus { lobby, .. } => {
            lobby.contains(':') || super::sessions::is_session(lobby)
        }
        _ => false,
    }
}

pub fn on_event(_lan: &Lan, ev: &Event) {
    if not_ours(ev) || hold(ev) {
        return;
    }
    notify(ev);
}

const MAX_HELD_PER_LOBBY: usize = 256;

/// Keeps a notification for a lobby whose join hasn't been answered yet (`held`).
fn hold(ev: &Event) -> bool {
    let (Event::LobbyUpdated { lobby }
    | Event::MemberUpdated { lobby, .. }
    | Event::MemberStatus { lobby, .. }) = ev
    else {
        return false;
    };
    match super::lock_sdk(&H, "eos.lobby.h").held.get_mut(lobby) {
        Some(q) => {
            if q.len() >= MAX_HELD_PER_LOBBY {
                q.pop_front();
            }
            q.push_back(ev.clone());
            true
        }
        None => false,
    }
}

fn notify(ev: &Event) {
    match ev {
        Event::SearchDone { search, results } => {
            let done = {
                let mut h = super::lock_sdk(&H, "eos.lobby.h");
                let Some((handle, cb, cd, ())) = h.search.finds.remove(search) else {
                    return;
                };
                if let Some(s) = h.search.searches.get_mut(&handle) {
                    s.results = results.clone();
                    s.searching = false;
                }
                (cb, cd)
            };
            trace("EOS_LobbySearch_Find(done)", || {
                format!("{} results", results.len())
            });
            let info = abi::Completion {
                ResultCode: SUCCESS,
                ClientData: done.1,
            };
            // SAFETY: `done.0` is the game-supplied EOS completion callback for `search_find`.
            unsafe { call(done.0, &info) };
        }
        Event::JoinDone { lobby, result } => {
            let joined = *result == JoinResult::Ok;
            let (token, count, evicted) = {
                let mut h = super::lock_sdk(&H, "eos.lobby.h");
                let Some(waiting) = h.joins.remove(lobby) else {
                    return;
                };
                h.joins_order.retain(|k| k != lobby);
                let count = waiting.len();
                const MAX_DELIVERING: usize = 128;
                let evicted = if h.delivering.len() >= MAX_DELIVERING
                    && let Some(&oldest) = h.delivering.keys().min()
                {
                    h.delivering.remove(&oldest).map(|(l, _, w)| (l, w))
                } else {
                    None
                };
                let token = h.next_delivery;
                h.next_delivery = h.next_delivery.wrapping_add(1);
                h.delivering.insert(token, (lobby.clone(), joined, waiting));
                (token, count, evicted)
            };
            if let Some((evicted_lobby, evicted_cbs)) = evicted {
                for (ecb, ecd) in evicted_cbs {
                    complete(ecb, ecd, LIMIT_EXCEEDED, &evicted_lobby);
                }
            }
            trace("EOS_Lobby_JoinLobby(done)", || {
                format!("{lobby} {result:?} ({count} call(s))")
            });
            let (code, id) = (join_result(*result), intern(lobby) as usize);
            let lobby_cb = lobby.clone();
            if !later_after(JOIN_LATENCY, move || {
                let Some((_, _, waiting)) =
                    super::lock_sdk(&H, "eos.lobby.h").delivering.remove(&token)
                else {
                    return;
                };
                for (cb, cd) in waiting {
                    let info = abi::CompletionId {
                        ResultCode: code,
                        ClientData: cd,
                        Id: id,
                    };
                    // SAFETY: `cb` is the game-supplied EOS completion callback for `join_lobby`.
                    unsafe { call(cb, &info) };
                }
                // Then what happened in the lobby meanwhile, in order — unless a newer
                // join for the same lobby is now in flight or delivering.
                let held = {
                    let mut h = super::lock_sdk(&H, "eos.lobby.h");
                    let newer = h.joins.contains_key(&lobby_cb)
                        || h.delivering.values().any(|(l, _, _)| l == &lobby_cb);
                    if newer {
                        VecDeque::new()
                    } else {
                        h.held_order.retain(|k| k != &lobby_cb);
                        h.held.remove(&lobby_cb).unwrap_or_default()
                    }
                };
                if joined {
                    for ev in &held {
                        notify(ev);
                    }
                }
            }) {
                let mut h = super::lock_sdk(&H, "eos.lobby.h");
                h.delivering.remove(&token);
                let newer = h.joins.contains_key(lobby)
                    || h.delivering.values().any(|(l, _, _)| l == lobby);
                if !newer {
                    h.held.remove(lobby);
                    h.held_order.retain(|k| k != lobby);
                }
            }
        }
        Event::LobbyUpdated { lobby } => {
            for_each_listener(Kind::LobbyUpdate, None, |f, cd| {
                let info = abi::LobbyUpdateInfo {
                    ClientData: cd,
                    LobbyId: intern(lobby),
                };
                // SAFETY: `f` is a registered `LobbyUpdate` listener accepting `*const LobbyUpdateInfo`.
                unsafe { call(f, &info) };
            });
        }
        Event::MemberUpdated { lobby, member } => {
            for_each_listener(Kind::LobbyMemberUpdate, None, |f, cd| {
                let info = abi::LobbyMemberUpdateInfo {
                    ClientData: cd,
                    LobbyId: intern(lobby),
                    TargetUserId: ids::puid(*member),
                };
                // SAFETY: `f` is a registered `LobbyMemberUpdate` listener accepting `*const LobbyMemberUpdateInfo`.
                unsafe { call(f, &info) };
            });
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            let code = match status {
                MemberStatus::Joined => 0,
                MemberStatus::Left => 1,
                MemberStatus::Disconnected => 2,
                MemberStatus::Kicked => 3,
                MemberStatus::Promoted => 4,
                MemberStatus::Closed => 5,
            };
            trace("LobbyMemberStatus", || {
                format!("{lobby} {member} {status:?}")
            });
            for_each_listener(Kind::LobbyMemberStatus, None, |f, cd| {
                let info = abi::LobbyMemberStatusInfo {
                    ClientData: cd,
                    LobbyId: intern(lobby),
                    TargetUserId: ids::puid(*member),
                    CurrentStatus: code,
                };
                // SAFETY: `f` is a registered `LobbyMemberStatus` listener accepting `*const LobbyMemberStatusInfo`.
                unsafe { call(f, &info) };
            });
        }
        Event::Invite {
            from,
            lobby: Some(lobby),
            connect,
        } if lobby.namespace == NS => receive_invite(*from, connect, lobby.clone()),
        _ => {}
    }
}

// ---- invites ----

/// A LAN invite reached us through EOS. The game hears it was received; once the player
/// accepts it (at once with auto-accept on; see invite.rs) it is
/// accepted through whichever event the game listens for: an accepted invite, else a
/// join accepted from the overlay.
fn receive_invite(from: peerparty_core::PeerId, connect: &str, lobby: Lobby) {
    let (invite_id, ui_event) =
        super::lock_sdk(&H, "eos.lobby.h")
            .invites
            .record("peerparty-invite-", lobby.clone(), from);
    let Some(me) = lan().map(|l| l.me()) else {
        return;
    };
    let (local, sender) = (ids::puid(me), ids::puid(from));
    trace("LobbyInvite", || {
        format!("{invite_id} lobby={} from={from}", lobby.id)
    });
    let decision = crate::invite::decision(from, connect, Some(&lobby));
    if decision.received() {
        for_each_listener(Kind::LobbyInviteReceived, None, |f, cd| {
            let info = abi::LobbyInviteReceivedInfo {
                ClientData: cd,
                InviteId: intern(&invite_id),
                LocalUserId: local,
                TargetUserId: sender,
            };
            // SAFETY: `f` is a registered `LobbyInviteReceived` listener.
            unsafe { call(f, &info) };
        });
    }
    if !decision.accept() {
        return;
    }
    if for_each_listener(Kind::LobbyInviteAccepted, None, |f, cd| {
        let info = abi::LobbyInviteAcceptedInfo {
            ClientData: cd,
            InviteId: intern(&invite_id),
            LocalUserId: local,
            TargetUserId: sender,
            LobbyId: intern(&lobby.id),
        };
        // SAFETY: `f` is a registered `LobbyInviteAccepted` listener.
        unsafe { call(f, &info) };
    }) {
        return;
    }
    for_each_listener(Kind::JoinLobbyAccepted, None, |f, cd| {
        let info = abi::JoinLobbyAcceptedInfo {
            ClientData: cd,
            LocalUserId: local,
            UiEventId: ui_event,
        };
        // SAFETY: `f` is a registered `JoinLobbyAccepted` listener.
        unsafe { call(f, &info) };
    });
}

#[cfg(test)]
#[path = "lobby_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lobby_tests_details.rs"]
mod tests_details;
