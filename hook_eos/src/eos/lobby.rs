//! EOS Lobby, LobbySearch, LobbyDetails and LobbyModification on the LAN core's lobbies
//! (namespace "eos.lobby").
//!
//! Handles are PeerParty objects: a details handle is a snapshot of one lobby, a search
//! handle holds a query and its results, a modification handle is an edited copy of a
//! lobby plus the caller's member changes, applied by UpdateLobby.

use peerparty_core::sync::traced::Mutex;
use std::collections::HashMap;
use std::ffi::c_char;
use std::sync::LazyLock;

use peerparty_core::{
    Attr, Event, Filter, JoinResult, Lan, Lobby, LobbyError, MemberStatus, Op, Permission, Value,
};

use super::abi::{self, result::*};
use super::ids::{self, intern, text};
use super::shared_handles::{
    AttrCopy, InviteQueue, NotifyRegistry, SearchStore, eos_count_fn, eos_fn, eos_notify_pair,
    eos_release, hand_out_details as insert_details, handle_key,
};
use super::{
    Kind, call, for_each_listener, hand_out, lan, later, later_after, owned_str, release, trace,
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

#[derive(Default)]
struct Handles {
    details: HashMap<usize, Box<Lobby>>,
    search: SearchStore<()>,
    mods: HashMap<usize, Box<ModObj>>,
    /// Lobby id -> (callback, client data) of each JoinLobby / JoinLobbyById waiting on
    /// the join in flight (a game may ask twice; every call is answered).
    joins: HashMap<String, Vec<(usize, usize)>>,
    /// Join answers already received from the LAN and waiting out JOIN_LATENCY before
    /// firing, keyed by a monotonic token so LeaveLobby/DestroyLobby can still cancel
    /// them and prevent a stale timer from firing SUCCESS or draining a newer join's
    /// held events.
    next_delivery: u64,
    delivering: HashMap<u64, (String, bool, Vec<(usize, usize)>)>,
    /// Lobby id -> its notifications (updates, member changes) held back while its join
    /// is in flight or its answer waits out JOIN_LATENCY: a game hears of the lobby
    /// only once its join has been answered, as from Epic.
    held: HashMap<String, Vec<Event>>,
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
        spec.max_members = max_members.max(1);
        spec.permission = permission;
        spec.allow_invites = v < abi::CREATELOBBY_ALLOW_INVITES
            || unsafe { std::ptr::addr_of!((*o).bAllowInvites).read() } != 0;
        if v >= abi::CREATELOBBY_BUCKET {
            let bucket_ptr = unsafe { std::ptr::addr_of!((*o).BucketId).read() };
            spec.bucket = unsafe { text(bucket_ptr) }.unwrap_or_default();
        }
        spec.host_migration = v < abi::CREATELOBBY_DISABLE_MIGRATION
            || unsafe { std::ptr::addr_of!((*o).bDisableHostMigration).read() } == 0;
        if v >= abi::CREATELOBBY_LOBBY_ID {
            let lobby_id_ptr = unsafe { std::ptr::addr_of!((*o).LobbyId).read() };
            spec.id = unsafe { text(lobby_id_ptr) }.unwrap_or_default();
        }
        spec.join_by_id = v >= abi::CREATELOBBY_JOIN_BY_ID
            && unsafe { std::ptr::addr_of!((*o).bEnableJoinById).read() } != 0;
        // bEnableRTCRoom and LocalRTCOptions follow bDisableHostMigration (eos_lobby_types.h),
        // one version on: in an older struct they'd be read from past its end.
        let rtc = v >= abi::CREATELOBBY_RTC
            && unsafe { std::ptr::addr_of!((*o).bEnableRTCRoom).read() } != 0;
        let rtc_options = if rtc {
            unsafe { std::ptr::addr_of!((*o).LocalRTCOptions).read() }
        } else {
            0
        };
        if rtc {
            super::rtc::lobby_voice(rtc_options);
        }
        // What LobbyDetails_CopyInfo says back, on every member's PC: kept with the lobby.
        let presence = v >= abi::CREATELOBBY_PRESENCE
            && unsafe { std::ptr::addr_of!((*o).bPresenceEnabled).read() } != 0;
        let rejoin = v >= abi::CREATELOBBY_JOIN_BY_ID
            && unsafe { std::ptr::addr_of!((*o).bRejoinAfterKickRequiresInvite).read() } != 0;
        for (key, on) in [(FLAG_PRESENCE, presence), (FLAG_RTC, rtc), (FLAG_REJOIN, rejoin)] {
            if on {
                peerparty_core::set_attr(&mut spec.attrs, Attr { key: key.into(), value: Value::Bool(true), public: true });
            }
        }
        match lan.create_lobby(spec) {
            Ok(l) => {
                if rtc {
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
        let mut waiting = h.joins.remove(id).unwrap_or_default();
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
    let err = {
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
        match start() {
            Ok(()) => {
                h.joins.entry(id.clone()).or_default().push((cb, cd));
                h.held.entry(id).or_default();
                return;
            }
            Err(e) => e,
        }
    };
    complete(cb, cd, lobby_error(err), &id);
}

unsafe fn member_action(
    o: *const abi::MemberActionOptions,
    cd: usize,
    cb: usize,
    act: fn(&Lan, &str, peerparty_core::PeerId) -> Result<(), LobbyError>,
) {
    let (id, target) = if o.is_null() {
        (String::new(), None)
    } else {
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
        let id = (!o.is_null()).then(|| unsafe { text((*o).LobbyId) }).flatten().unwrap_or_default();
        let r = lan().map_or(Err(LobbyError::NotFound), |l| l.destroy(&id));
        drop_join(&id);
        complete(cb, cd, r.map_or_else(lobby_error, |_| SUCCESS), &id);
    };
    leave_lobby(_h: usize, o: *const abi::LobbyIdOptions, cd: usize, cb: usize) => {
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
        unsafe { member_action(o, cd, cb, |l, id, t| l.promote(id, t)) }
    };
    kick_member(_h: usize, o: *const abi::MemberActionOptions, cd: usize, cb: usize) => {
        unsafe { member_action(o, cd, cb, |l, id, t| l.kick(id, t)) }
    };
    hard_mute_member(_h: usize, o: *const abi::LobbyHardMuteMemberOptions, cd: usize, cb: usize) => {
        let (id, target) = if o.is_null() {
            (String::new(), 0)
        } else {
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
            unsafe { call(cb, &info) };
        });
    };
    query_invites(_h: usize, o: *const abi::LocalUserOptions, cd: usize, cb: usize) => {
        let local = if o.is_null() { 0 } else { unsafe { (*o).LocalUserId } };
        NotifyRegistry::complete_local_user(cb, cd, local);
    };
}

const CONNECT_STRING_PREFIX: &str = "peerparty:lobby:";

unsafe fn copy_connect_buffer(s: &str, out: *mut c_char, len: *mut u32) -> i32 {
    if len.is_null() {
        return INVALID_PARAMETERS;
    }
    let Some(need) = s.len().checked_add(1).and_then(|n| u32::try_from(n).ok()) else {
        return LIMIT_EXCEEDED;
    };
    unsafe {
        if out.is_null() || *len < need {
            *len = need;
            return LIMIT_EXCEEDED;
        }
        std::ptr::copy_nonoverlapping(s.as_ptr(), out as *mut u8, s.len());
        *out.add(s.len()) = 0;
        *len = need;
    }
    SUCCESS
}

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
        let Some(id) = (unsafe { text((*o).LobbyId) }).filter(|s| !s.is_empty()) else {
            return INVALID_PARAMETERS;
        };
        if !lan().is_some_and(|l| l.lobby(&id).is_some()) {
            return NOT_FOUND;
        }
        let connect = format!("{CONNECT_STRING_PREFIX}{id}");
        unsafe { copy_connect_buffer(&connect, out, len) }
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
        let Some(raw) = (unsafe { text((*o).ConnectString) }) else {
            return INVALID_PARAMETERS;
        };
        let Some(id) = parse_connect_lobby_id(&raw) else {
            return INVALID_PARAMETERS;
        };
        unsafe { copy_connect_buffer(id, out, len) }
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
    mod_release(h) => { super::lock_sdk(&H, "eos.lobby.h").mods.remove(&h); };
    search_release(h) => { super::lock_sdk(&H, "eos.lobby.h").search.release(h); };
    details_release(h) => { super::lock_sdk(&H, "eos.lobby.h").details.remove(&h); };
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
            q.push(ev.clone());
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
            unsafe { call(done.0, &info) };
        }
        Event::JoinDone { lobby, result } => {
            let joined = *result == JoinResult::Ok;
            let (token, count) = {
                let mut h = super::lock_sdk(&H, "eos.lobby.h");
                let Some(waiting) = h.joins.remove(lobby) else {
                    return;
                };
                let count = waiting.len();
                let token = h.next_delivery;
                h.next_delivery = h.next_delivery.wrapping_add(1);
                h.delivering.insert(token, (lobby.clone(), joined, waiting));
                (token, count)
            };
            trace("EOS_Lobby_JoinLobby(done)", || {
                format!("{lobby} {result:?} ({count} call(s))")
            });
            let (code, id) = (join_result(*result), intern(lobby) as usize);
            let lobby = lobby.clone();
            later_after(JOIN_LATENCY, move || {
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
                    unsafe { call(cb, &info) };
                }
                // Then what happened in the lobby meanwhile, in order — unless a newer
                // join for the same lobby is now in flight or delivering.
                let held = {
                    let mut h = super::lock_sdk(&H, "eos.lobby.h");
                    let newer = h.joins.contains_key(&lobby)
                        || h.delivering.values().any(|(l, _, _)| l == &lobby);
                    if newer {
                        Vec::new()
                    } else {
                        h.held.remove(&lobby).unwrap_or_default()
                    }
                };
                if joined {
                    for ev in &held {
                        notify(ev);
                    }
                }
            });
        }
        Event::LobbyUpdated { lobby } => {
            for_each_listener(Kind::LobbyUpdate, None, |f, cd| {
                let info = abi::LobbyUpdateInfo {
                    ClientData: cd,
                    LobbyId: intern(lobby),
                };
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
        unsafe { call(f, &info) };
    });
}

fn hand_out_details(lobby: Lobby, out: *mut usize) -> i32 {
    unsafe { insert_details(&mut super::lock_sdk(&H, "eos.lobby.h").details, lobby, out) }
}

eos_fn! {
    send_invite(_h: usize, o: *const abi::SendInviteOptions, cd: usize, cb: usize) => {
        let (id, target) = if o.is_null() {
            (String::new(), None)
        } else {
            unsafe { (text((*o).LobbyId).unwrap_or_default(), ids::peer_of_puid((*o).TargetUserId)) }
        };
        let lobby = lan().and_then(|l| l.lobby(&id));
        let r = match (lan(), lobby, target) {
            (Some(l), Some(lobby), Some(t)) => {
                let connect = crate::invite::connect_of(crate::net::Front::Steam);
                if l.invite(Some(t), &connect, Some(&lobby)) > 0 { SUCCESS } else { NOT_FOUND }
            }
            (_, None, _) => NOT_FOUND,
            _ => INVALID_USER,
        };
        trace("EOS_Lobby_SendInvite", || format!("{id} -> {target:?} {r}"));
        complete(cb, cd, r, &id);
    };
    reject_invite(_h: usize, o: *const abi::RejectInviteOptions, cd: usize, cb: usize) => {
        let id = (!o.is_null()).then(|| unsafe { text((*o).InviteId) }).flatten().unwrap_or_default();
        let r = super::lock_sdk(&H, "eos.lobby.h").invites.reject(&id);
        complete(cb, cd, r, &id);
    };
    invite_id_by_index(_h: usize, o: *const abi::IndexOptions, buf: *mut c_char, len: *mut i32) -> i32 => {
        unsafe { super::lock_sdk(&H, "eos.lobby.h").invites.copy_id_by_index(o, buf, len) }
    };
    copy_by_invite(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let id = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        let mut h = super::lock_sdk(&H, "eos.lobby.h");
        match h.invites.by_invite_id(&id) {
            Some(l) => unsafe { insert_details(&mut h.details, l, out) },
            None => NOT_FOUND,
        }
    };
    copy_by_ui_event(_h: usize, o: *const abi::UiEventIdOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let ev = unsafe { (*o).UiEventId };
        let mut h = super::lock_sdk(&H, "eos.lobby.h");
        match h.invites.by_ui_event(ev) {
            Some(l) => unsafe { insert_details(&mut h.details, l, out) },
            None => NOT_FOUND,
        }
    };
}

// ---- modification ----

fn with_mod(handle: usize, f: impl FnOnce(&mut ModObj) -> i32) -> i32 {
    match super::lock_sdk(&H, "eos.lobby.h").mods.get_mut(&handle) {
        Some(m) => f(m),
        None => INVALID_PARAMETERS,
    }
}

eos_fn! {
    update_lobby_modification(_h: usize, o: *const abi::LobbyIdOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let id = unsafe { text((*o).LobbyId) }.unwrap_or_default();
        let Some(lobby) = lan().and_then(|l| l.lobby(&id)) else {
            return NOT_FOUND;
        };
        let m = Box::new(ModObj {
            lobby_id: id,
            edited: lobby,
            lobby_changed: false,
            member_set: Vec::new(),
            member_remove: Vec::new(),
        });
        let k = handle_key(&*m);
        super::lock_sdk(&H, "eos.lobby.h").mods.insert(k, m);
        unsafe { *out = k };
        SUCCESS
    };
    mod_set_bucket(h: usize, o: *const abi::PtrOptions) -> i32 => {
        let Some(b) = (!o.is_null()).then(|| unsafe { text((*o).Value as *const c_char) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { m.edited.bucket = b; m.lobby_changed = true; SUCCESS })
    };
    mod_set_permission(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let Some(p) = u8::try_from(unsafe { (*o).Value }).ok().and_then(Permission::from_u8) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { m.edited.permission = p; m.lobby_changed = true; SUCCESS })
    };
    mod_set_max_members(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let n = unsafe { (*o).Value };
        with_mod(h, |m| { m.edited.max_members = n.max(1); m.lobby_changed = true; SUCCESS })
    };
    mod_set_invites(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { m.edited.allow_invites = allow; m.lobby_changed = true; SUCCESS })
    };
    mod_ignore(h: usize, _o: usize) -> i32 => with_mod(h, |_| SUCCESS);
    mod_add_attribute(h: usize, o: *const abi::AddAttributeOptions) -> i32 => {
        let Some(a) = (!o.is_null()).then(|| unsafe { AttrCopy::read((*o).Attribute, (*o).Visibility) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        crate::log!("eos-lan lobby attribute {} = {:?} ({})", a.key, a.value, if a.public { "public" } else { "private" });
        if ours(&a) { return INVALID_PARAMETERS; }
        with_mod(h, |m| { peerparty_core::set_attr(&mut m.edited.attrs, a); m.lobby_changed = true; SUCCESS })
    };
    mod_remove_attribute(h: usize, o: *const abi::KeyOptions) -> i32 => {
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        if k.starts_with(char::from(1)) { return INVALID_PARAMETERS; }
        with_mod(h, |m| { peerparty_core::remove_attr(&mut m.edited.attrs, &k); m.lobby_changed = true; SUCCESS })
    };
    mod_add_member_attribute(h: usize, o: *const abi::AddAttributeOptions) -> i32 => {
        let Some(a) = (!o.is_null()).then(|| unsafe { AttrCopy::read((*o).Attribute, (*o).Visibility) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| {
            m.member_remove.retain(|k| !k.eq_ignore_ascii_case(&a.key));
            peerparty_core::set_attr(&mut m.member_set, a);
            SUCCESS
        })
    };
    mod_remove_member_attribute(h: usize, o: *const abi::KeyOptions) -> i32 => {
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { peerparty_core::remove_attr(&mut m.member_set, &k); m.member_remove.push(k); SUCCESS })
    };
    update_lobby(_h: usize, o: *const abi::UpdateLobbyOptions, cd: usize, cb: usize) => {
        let m = (!o.is_null())
            .then(|| {
                let h = super::lock_sdk(&H, "eos.lobby.h");
                h.mods.get(&unsafe { (*o).LobbyModificationHandle }).map(|m| (
                    m.lobby_id.clone(),
                    m.lobby_changed.then(|| m.edited.clone()),
                    m.member_set.clone(),
                    m.member_remove.clone(),
                ))
            })
            .flatten();
        let Some((id, edited, set, remove)) = m else {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        };
        let r = lan().map_or(Err(LobbyError::NotFound), |l| l.update(&id, edited.as_ref(), &set, &remove));
        trace("EOS_Lobby_UpdateLobby", || format!("{id} lobby={} member_set={} -> {r:?}", edited.is_some(), set.len()));
        complete(cb, cd, r.map_or_else(lobby_error, |_| SUCCESS), &id);
    };
}

// ---- search ----

fn filter_matches(f: &Filter, key: &str, op: Op) -> bool {
    match f {
        Filter::Attr {
            key: k, op: fop, ..
        } => k.eq_ignore_ascii_case(key) && *fop == op,
        Filter::Bucket { op: fop, .. } => key.eq_ignore_ascii_case("bucket") && *fop == op,
        Filter::MinMembers(_) => key.eq_ignore_ascii_case("mincurrentmembers"),
        Filter::MinSlots(_) => key.eq_ignore_ascii_case("minslotsavailable"),
    }
}

eos_fn! {
    create_search(_h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        unsafe { super::lock_sdk(&H, "eos.lobby.h").search.create(NS, o, out) }
    };
    search_set_lobby_id(h: usize, o: *const abi::PtrOptions) -> i32 => {
        let id = (!o.is_null()).then(|| unsafe { text((*o).Value as *const c_char) }).flatten();
        super::lock_sdk(&H, "eos.lobby.h").search.set_id(h, id)
    };
    search_set_target(h: usize, o: *const abi::PtrOptions) -> i32 => {
        unsafe { super::lock_sdk(&H, "eos.lobby.h").search.set_target(h, o) }
    };
    search_set_parameter(h: usize, o: *const abi::SetParameterOptions) -> i32 => {
        let Some(a) = (!o.is_null()).then(|| unsafe { AttrCopy::read((*o).Parameter, abi::VISIBILITY_PUBLIC) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        let op = AttrCopy::op(unsafe { (*o).ComparisonOp });
        let as_int = |v: &Value| match v {
            Value::Int(i) => *i,
            Value::Double(d) => *d as i64,
            _ => 0,
        };
        let filter = match a.key.to_ascii_lowercase().as_str() {
            "bucket" => Filter::Bucket { op, value: a.value.text() },
            "mincurrentmembers" => Filter::MinMembers(as_int(&a.value)),
            "minslotsavailable" => Filter::MinSlots(as_int(&a.value)),
            _ => Filter::Attr { key: a.key.clone(), op, value: a.value.clone() },
        };
        let key = a.key;
        super::lock_sdk(&H, "eos.lobby.h").search.with_mut(h, |s| {
            s.query.filters.retain(|f| !filter_matches(f, &key, op));
            s.query.filters.push(filter);
            SUCCESS
        })
    };
    search_remove_parameter(h: usize, o: *const abi::RemoveParameterOptions) -> i32 => {
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        let op = AttrCopy::op(unsafe { (*o).ComparisonOp });
        super::lock_sdk(&H, "eos.lobby.h").search.with_mut(h, |s| {
            let before = s.query.filters.len();
            s.query.filters.retain(|f| !filter_matches(f, &k, op));
            if s.query.filters.len() == before { NOT_FOUND } else { SUCCESS }
        })
    };
    search_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let n = unsafe { (*o).Value };
        if n == 0 || n > 200 { return INVALID_PARAMETERS; }
        super::lock_sdk(&H, "eos.lobby.h").search.with_mut(h, |s| { s.query.max_results = n; SUCCESS })
    };
    search_find(h: usize, _o: usize, cd: usize, cb: usize) => {
        let Some(lan) = lan() else {
            return later(move || unsafe { call(cb, &abi::Completion { ResultCode: NO_CONNECTION, ClientData: cd }) });
        };
        let err = {
            let mut hs = super::lock_sdk(&H, "eos.lobby.h");
            match hs.search.searches.get_mut(&h) {
                Some(s) if s.searching => Some(ALREADY_PENDING),
                Some(s) => {
                    // Exactly one of: a lobby id, a member, or attribute parameters.
                    let modes = s.query.lobby_id.is_some() as u8
                        + s.query.member.is_some() as u8
                        + (!s.query.filters.is_empty()) as u8;
                    if modes != 1 {
                        Some(INVALID_PARAMETERS)
                    } else {
                        s.searching = true;
                        s.results.clear();
                        let q = s.query.clone();
                        trace("EOS_LobbySearch_Find", || format!("{q:?}"));
                        let id = lan.search(q);
                        hs.search.finds.insert(id, (h, cb, cd, ()));
                        None
                    }
                }
                None => Some(INVALID_PARAMETERS),
            }
        };
        if let Some(r) = err {
            later(move || unsafe { call(cb, &abi::Completion { ResultCode: r, ClientData: cd }) });
        }
    };
    search_copy_result(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let mut hs = super::lock_sdk(&H, "eos.lobby.h");
        match unsafe { hs.search.get_result(h, o, INVALID_PARAMETERS) } {
            Ok(lobby) => unsafe { insert_details(&mut hs.details, lobby, out) },
            Err(code) => code,
        }
    };
    copy_details_handle(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let id = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        let Some(lobby) = lan().and_then(|l| l.lobby(&id)) else { return NOT_FOUND; };
        hand_out_details(lobby, out)
    };
}

// ---- details ----

fn with_details<R>(h: usize, missing: R, f: impl FnOnce(&Lobby) -> R) -> R {
    match super::lock_sdk(&H, "eos.lobby.h").details.get(&h) {
        Some(l) => f(l),
        None => missing,
    }
}

/// Lobby settings only CopyInfo reports, kept as attributes the game never sees (a key
/// starting with a control character no game sets): the presence flag, the voice room,
/// and whether a kicked member needs an invite to come back.
const FLAG_PRESENCE: &str = "\u{1}eos:presence";
const FLAG_RTC: &str = "\u{1}eos:rtc";
const FLAG_REJOIN: &str = "\u{1}eos:rejoin";

/// Whether a lobby has a voice room (its creator asked for one).
pub(crate) fn has_rtc_room(l: &Lobby) -> bool {
    l.attr(FLAG_RTC).is_some()
}

fn ours(a: &Attr) -> bool {
    a.key.starts_with('\u{1}')
}

fn game_attrs(l: &Lobby) -> Vec<&Attr> {
    l.attrs.iter().filter(|a| !ours(a)).collect()
}

fn flag(l: &Lobby, key: &str) -> i32 {
    l.attr(key).is_some() as i32
}

fn member_attrs(h: usize, target: usize) -> Option<Vec<Attr>> {
    let peer = ids::peer_of_puid(target)?;
    with_details(h, None, |l| l.member(peer).map(|m| m.attrs.clone()))
}

eos_count_fn! {
    invite_count(_h, _o) -> u32 => super::lock_sdk(&H, "eos.lobby.h").invites.count();
    search_count(h, _o) -> u32 => super::lock_sdk(&H, "eos.lobby.h").search.count(h);
    details_owner(h, _o) -> usize => with_details(h, 0, |l| ids::puid(l.owner));
    details_attr_count(h, _o) -> u32 => with_details(h, 0, |l| game_attrs(l).len() as u32);
    details_member_count(h, _o) -> u32 => with_details(h, 0, |l| l.members.len() as u32);
}

eos_fn! {
    details_copy_info(h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let Some(l) = with_details(h, None, |l| Some(l.clone())) else {
            return INVALID_PARAMETERS;
        };
        let mut keep = Vec::new();
        let info = abi::LobbyDetailsInfo {
            ApiVersion: abi::LOBBYDETAILS_INFO_API,
            LobbyId: owned_str(&mut keep, &l.id),
            LobbyOwnerUserId: ids::puid(l.owner),
            PermissionLevel: l.permission as i32,
            AvailableSlots: l.open_slots(),
            MaxMembers: l.max_members,
            bAllowInvites: l.allow_invites as i32,
            BucketId: owned_str(&mut keep, &l.bucket),
            bAllowHostMigration: l.host_migration as i32,
            bRTCRoomEnabled: flag(&l, FLAG_RTC),
            bAllowJoinById: l.join_by_id as i32,
            bRejoinAfterKickRequiresInvite: flag(&l, FLAG_REJOIN),
            bPresenceEnabled: flag(&l, FLAG_PRESENCE),
            AllowedPlatformIds: 0,
            AllowedPlatformIdsCount: 0,
        };
        unsafe { *out = hand_out(info, keep) };
        SUCCESS
    };
    details_attr_by_index(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let i = unsafe { (*o).Value } as usize;
        match with_details(h, None, |l| game_attrs(l).get(i).map(|a| (*a).clone())) {
            Some(a) => { unsafe { *out = hand_out_attr(&a) }; SUCCESS }
            None => INVALID_PARAMETERS,
        }
    };
    details_attr_by_key(h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let k = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        match with_details(h, None, |l| l.attr(&k).filter(|a| !ours(a)).cloned()) {
            Some(a) => { unsafe { *out = hand_out_attr(&a) }; SUCCESS }
            None => {
                let have = with_details(h, String::new(), |l| {
                    game_attrs(l).iter().map(|a| a.key.as_str()).collect::<Vec<_>>().join(",")
                });
                crate::log!("eos-lan LobbyDetails attribute {k} not found (has: {have})");
                NOT_FOUND
            }
        }
    };
    details_member_by_index(h: usize, o: *const abi::U32Options) -> usize => {
        if o.is_null() { return 0; }
        let i = unsafe { (*o).Value } as usize;
        with_details(h, 0, |l| l.members.get(i).map_or(0, |m| ids::puid(m.id)))
    };
    details_member_attr_count(h: usize, o: *const abi::PtrOptions) -> u32 => {
        if o.is_null() { return 0; }
        member_attrs(h, unsafe { (*o).Value }).map_or(0, |a| a.len() as u32)
    };
    details_member_attr_by_index(h: usize, o: *const abi::TargetAttrIndexOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let (target, i) = unsafe { ((*o).TargetUserId, (*o).AttrIndex as usize) };
        match member_attrs(h, target).and_then(|a| a.get(i).cloned()) {
            Some(a) => { unsafe { *out = hand_out_attr(&a) }; SUCCESS }
            None => INVALID_PARAMETERS,
        }
    };
    details_member_attr_by_key(h: usize, o: *const abi::TargetAttrKeyOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let (target, k) = unsafe { ((*o).TargetUserId, text((*o).AttrKey).unwrap_or_default()) };
        match member_attrs(h, target).and_then(|a| peerparty_core::find_attr(&a, &k).cloned()) {
            Some(a) => { unsafe { *out = hand_out_attr(&a) }; SUCCESS }
            None => NOT_FOUND,
        }
    };
    details_member_info(h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let target = unsafe { (*o).Value };
        if member_attrs(h, target).is_none() { return NOT_FOUND; }
        let info = abi::LobbyMemberInfo {
            ApiVersion: abi::LOBBYDETAILS_MEMBERINFO_API,
            UserId: target,
            // EOS_OPT_Unknown; every LAN peer is on this platform.
            Platform: 0,
            bAllowsCrossplay: 1,
        };
        unsafe { *out = hand_out(info, Vec::new()) };
        SUCCESS
    };
}

#[cfg(test)]
mod tests {
    use super::super::shared_handles::MAX_INVITES;
    use super::*;

    /// A second JoinLobby for a lobby already being joined waits on the same join (it
    /// used to replace the first call's callback, which then never came), and the
    /// lobby's notifications are held until the join is answered.
    #[test]
    fn joins_in_flight_hold_their_lobbys_notifications() {
        let _guard = super::super::test_lock();
        let id = "test-join-in-flight".to_string();
        let mut started = 0;
        begin_join(id.clone(), 1, 10, || {
            started += 1;
            Ok(())
        });
        begin_join(id.clone(), 2, 20, || {
            started += 1;
            Ok(())
        });
        assert_eq!(started, 1, "one join for both calls");
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.lobby.h").joins[&id],
            vec![(1, 10), (2, 20)]
        );
        let ev = Event::MemberStatus {
            lobby: id.clone(),
            member: peerparty_core::PeerId([4; 16]),
            status: MemberStatus::Joined,
        };
        assert!(hold(&ev));
        assert!(!hold(&Event::LobbyUpdated {
            lobby: "another".into()
        }));
        assert_eq!(crate::eos::lock_sdk(&H, "eos.lobby.h").held[&id], vec![ev]);
        // Given up on (left before the answer): nothing stays held or waiting.
        {
            let mut h = crate::eos::lock_sdk(&H, "eos.lobby.h");
            h.joins.get_mut(&id).unwrap().clear();
        }
        drop_join(&id);
        assert!(
            !crate::eos::lock_sdk(&H, "eos.lobby.h")
                .joins
                .contains_key(&id)
                && !crate::eos::lock_sdk(&H, "eos.lobby.h")
                    .held
                    .contains_key(&id)
        );
        assert!(!hold(&Event::LobbyUpdated { lobby: id }));
    }

    #[test]
    fn invites_and_ui_events_are_bounded() {
        let mut h = Handles::default();
        let from = peerparty_core::PeerId([5; 16]);
        let mut last = (String::new(), 0);
        for _ in 0..100 {
            last = h.invites.record("peerparty-invite-", Lobby::new(NS), from);
        }
        assert_eq!(h.invites.invites.len(), MAX_INVITES);
        assert_eq!(h.invites.ui_events.len(), MAX_INVITES);
        assert!(h.invites.ui_events.contains_key(&last.1));
        assert!(!h.invites.ui_events.contains_key(&1));
    }

    #[test]
    fn resolve_and_error_and_event_filter_mappings() {
        for name in [
            "EOS_Lobby_CreateLobby",
            "EOS_Lobby_JoinLobby",
            "EOS_Lobby_JoinLobbyById",
            "EOS_Lobby_LeaveLobby",
            "EOS_Lobby_DestroyLobby",
            "EOS_Lobby_UpdateLobbyModification",
            "EOS_Lobby_UpdateLobby",
            "EOS_Lobby_CreateLobbySearch",
            "EOS_Lobby_CopyLobbyDetailsHandle",
            "EOS_Lobby_RemoveNotifyLobbyUpdateReceived",
            "EOS_LobbyModification_AddAttribute",
            "EOS_LobbySearch_SetParameter",
            "EOS_LobbyDetails_CopyInfo",
        ] {
            assert!(resolve(name).is_some(), "missing {name}");
        }
        assert!(resolve("EOS_Lobby_Unknown").is_none());

        assert_eq!(join_result(JoinResult::Ok), SUCCESS);
        assert_eq!(join_result(JoinResult::Full), LOBBY_TOO_MANY_PLAYERS);
        assert_eq!(join_result(JoinResult::NotFound), NOT_FOUND);
        assert_eq!(join_result(JoinResult::NotAllowed), LOBBY_NOT_ALLOWED);
        assert_eq!(join_result(JoinResult::WrongSecret), LOBBY_NOT_ALLOWED);
        assert_eq!(join_result(JoinResult::TimedOut), TIMED_OUT);

        assert_eq!(lobby_error(LobbyError::NotFound), NOT_FOUND);
        assert_eq!(lobby_error(LobbyError::NotMember), NOT_FOUND);
        assert_eq!(lobby_error(LobbyError::OwnerUnknown), NOT_FOUND);
        assert_eq!(
            lobby_error(LobbyError::AlreadyIn),
            LOBBY_PRESENCE_LOBBY_EXISTS
        );
        assert_eq!(lobby_error(LobbyError::NotOwner), LOBBY_NOT_OWNER);

        assert!(not_ours(&Event::LobbyUpdated {
            lobby: "steam:123".into()
        }));
        assert!(!not_ours(&Event::LobbyUpdated {
            lobby: "plain-lobby".into()
        }));
        assert!(!not_ours(&Event::PeerJoined(peerparty_core::PeerId(
            [1; 16]
        ))));
    }

    #[test]
    fn create_lobby_with_null_options_completes_with_invalid_parameters() {
        let _guard = super::super::test_lock();
        use std::sync::atomic::{AtomicI32, Ordering};
        static GOT_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn cb(info: *const abi::CompletionId) {
            GOT_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }
        unsafe { create_lobby(0, std::ptr::null(), 1, cb as *const () as usize) };
        super::super::run_later();
        assert_eq!(GOT_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
    }

    #[test]
    fn lobby_modification_handles_setters_bounds_and_internal_flags() {
        let mut l = Lobby::new(NS);
        l.id = "mod-test-lobby".into();
        let m = Box::new(ModObj {
            lobby_id: l.id.clone(),
            edited: l,
            lobby_changed: false,
            member_set: Vec::new(),
            member_remove: Vec::new(),
        });
        let mh = handle_key(&*m);
        crate::eos::lock_sdk(&H, "eos.lobby.h").mods.insert(mh, m);

        // Null option guards and invalid handle.
        assert_eq!(
            unsafe { mod_set_bucket(mh, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { mod_set_permission(mh, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { mod_set_max_members(mh, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { mod_set_invites(mh, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(unsafe { mod_ignore(0xBAD, 0) }, INVALID_PARAMETERS);
        assert_eq!(unsafe { mod_ignore(mh, 0) }, SUCCESS);

        let bucket_opts = abi::PtrOptions {
            ApiVersion: 1,
            Value: c"region:eu".as_ptr() as usize,
        };
        assert_eq!(unsafe { mod_set_bucket(mh, &bucket_opts) }, SUCCESS);

        // Invalid permission rejected; valid permission applied.
        assert_eq!(
            unsafe {
                mod_set_permission(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: 99,
                    },
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                mod_set_permission(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: -1,
                    },
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                mod_set_permission(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: 1,
                    },
                )
            },
            SUCCESS
        );

        // Max members 0 clamps to 1.
        assert_eq!(
            unsafe {
                mod_set_max_members(
                    mh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.lobby.h").mods[&mh]
                .edited
                .max_members,
            1
        );
        assert_eq!(
            unsafe {
                mod_set_max_members(
                    mh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 8,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_set_invites(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            SUCCESS
        );

        // Internal '\x01' flag keys cannot be added or removed by the game.
        let bad_attr_data = abi::AttributeData {
            ApiVersion: 1,
            Key: c"\x01eos:rtc".as_ptr(),
            Value: abi::AttrValue { AsBool: 1 },
            ValueType: abi::ATTR_BOOL,
        };
        assert_eq!(
            unsafe {
                mod_add_attribute(
                    mh,
                    &abi::AddAttributeOptions {
                        ApiVersion: 1,
                        Attribute: &bad_attr_data,
                        Visibility: 0,
                    },
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                mod_remove_attribute(
                    mh,
                    &abi::KeyOptions {
                        ApiVersion: 1,
                        Key: c"\x01eos:rtc".as_ptr(),
                    },
                )
            },
            INVALID_PARAMETERS
        );

        // Normal lobby and member attributes.
        let good_attr = abi::AttributeData {
            ApiVersion: 1,
            Key: c"map".as_ptr(),
            Value: abi::AttrValue {
                AsUtf8: c"arena".as_ptr(),
            },
            ValueType: abi::ATTR_STRING,
        };
        assert_eq!(
            unsafe {
                mod_add_attribute(
                    mh,
                    &abi::AddAttributeOptions {
                        ApiVersion: 1,
                        Attribute: &good_attr,
                        Visibility: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_add_member_attribute(
                    mh,
                    &abi::AddAttributeOptions {
                        ApiVersion: 1,
                        Attribute: &good_attr,
                        Visibility: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_remove_member_attribute(
                    mh,
                    &abi::KeyOptions {
                        ApiVersion: 1,
                        Key: c"MAP".as_ptr(),
                    },
                )
            },
            SUCCESS
        );
        {
            let h = crate::eos::lock_sdk(&H, "eos.lobby.h");
            let obj = &h.mods[&mh];
            assert_eq!(obj.edited.bucket, "region:eu");
            assert_eq!(obj.edited.max_members, 8);
            assert!(!obj.edited.allow_invites);
            assert!(obj.lobby_changed);
            assert!(obj.member_set.is_empty());
            assert_eq!(obj.member_remove, vec!["MAP".to_string()]);
        }
        unsafe { mod_release(mh) };
        assert!(
            !crate::eos::lock_sdk(&H, "eos.lobby.h")
                .mods
                .contains_key(&mh)
        );
    }

    #[test]
    fn lobby_search_parameters_filters_bounds_and_copy_result() {
        let mut sh = 0usize;
        assert_eq!(
            unsafe {
                create_search(
                    0,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 10,
                    },
                    &mut sh,
                )
            },
            SUCCESS
        );
        assert_ne!(sh, 0);

        // Max results bounds: 0 and >200 rejected.
        assert_eq!(
            unsafe { search_set_max(sh, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                search_set_max(
                    sh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                search_set_max(
                    sh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 201,
                    },
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                search_set_max(
                    sh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 50,
                    },
                )
            },
            SUCCESS
        );

        // Set bucket, mincurrentmembers, minslotsavailable, and custom attribute.
        let bucket_param = abi::AttributeData {
            ApiVersion: 1,
            Key: c"bucket".as_ptr(),
            Value: abi::AttrValue {
                AsUtf8: c"coop".as_ptr(),
            },
            ValueType: abi::ATTR_STRING,
        };
        let min_m = abi::AttributeData {
            ApiVersion: 1,
            Key: c"MinCurrentMembers".as_ptr(),
            Value: abi::AttrValue { AsInt64: 2 },
            ValueType: abi::ATTR_INT64,
        };
        let min_s = abi::AttributeData {
            ApiVersion: 1,
            Key: c"MinSlotsAvailable".as_ptr(),
            Value: abi::AttrValue { AsDouble: 3.0 },
            ValueType: abi::ATTR_DOUBLE,
        };
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &bucket_param,
                        ComparisonOp: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &min_m,
                        ComparisonOp: 3,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &min_s,
                        ComparisonOp: 3,
                    },
                )
            },
            SUCCESS
        );
        // Setting bucket again overwrites instead of duplicating.
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &bucket_param,
                        ComparisonOp: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.lobby.h").search.searches[&sh]
                .query
                .filters
                .len(),
            3
        );

        // Remove parameter (case-insensitive) -> SUCCESS then NOT_FOUND.
        assert_eq!(
            unsafe {
                search_remove_parameter(
                    sh,
                    &abi::RemoveParameterOptions {
                        ApiVersion: 1,
                        Key: c"BUCKET".as_ptr(),
                        ComparisonOp: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_remove_parameter(
                    sh,
                    &abi::RemoveParameterOptions {
                        ApiVersion: 1,
                        Key: c"BUCKET".as_ptr(),
                        ComparisonOp: 0,
                    },
                )
            },
            NOT_FOUND
        );

        // Inject a result and copy details handle.
        let mut found = Lobby::new(NS);
        found.id = "search-hit-1".into();
        if let Some(entry) = crate::eos::lock_sdk(&H, "eos.lobby.h")
            .search
            .searches
            .get_mut(&sh)
        {
            entry.results.push(found);
        }
        assert_eq!(unsafe { search_count(sh, 0) }, 1);
        let mut dh = 0usize;
        assert_eq!(
            unsafe {
                search_copy_result(
                    sh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 1,
                    },
                    &mut dh,
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                search_copy_result(
                    sh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                    &mut dh,
                )
            },
            SUCCESS
        );
        assert_ne!(dh, 0);
        unsafe {
            details_release(dh);
            search_release(sh);
        }
    }

    #[test]
    fn lobby_details_reports_flags_hides_internal_attrs_and_exposes_members() {
        let owner = peerparty_core::PeerId([0x41; 16]);
        let guest = peerparty_core::PeerId([0x42; 16]);
        let mut l = Lobby::new(NS);
        l.id = "det-lobby".into();
        l.owner = owner;
        l.bucket = "ranked".into();
        l.max_members = 4;
        l.join_by_id = true;
        peerparty_core::set_attr(
            &mut l.attrs,
            Attr {
                key: FLAG_PRESENCE.into(),
                value: Value::Bool(true),
                public: true,
            },
        );
        peerparty_core::set_attr(
            &mut l.attrs,
            Attr {
                key: FLAG_RTC.into(),
                value: Value::Bool(true),
                public: true,
            },
        );
        peerparty_core::set_attr(
            &mut l.attrs,
            Attr {
                key: FLAG_REJOIN.into(),
                value: Value::Bool(true),
                public: true,
            },
        );
        peerparty_core::set_attr(
            &mut l.attrs,
            Attr {
                key: "mode".into(),
                value: Value::Str("ctf".into()),
                public: true,
            },
        );
        l.members.push(peerparty_core::Member {
            id: owner,
            attrs: vec![Attr {
                key: "ready".into(),
                value: Value::Bool(true),
                public: true,
            }],
        });
        l.members.push(peerparty_core::Member {
            id: guest,
            attrs: Vec::new(),
        });

        let mut dh = 0usize;
        assert_eq!(hand_out_details(l, &mut dh), SUCCESS);
        assert_eq!(unsafe { details_owner(dh, 0) }, ids::puid(owner));
        assert_eq!(
            unsafe { details_attr_count(dh, 0) },
            1,
            "internal flags hidden"
        );
        assert_eq!(unsafe { details_member_count(dh, 0) }, 2);
        assert_eq!(
            unsafe {
                details_member_by_index(
                    dh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            ids::puid(owner)
        );
        assert_eq!(
            unsafe {
                details_member_by_index(
                    dh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 5,
                    },
                )
            },
            0
        );

        let mut info_ptr = 0usize;
        assert_eq!(unsafe { details_copy_info(dh, 0, &mut info_ptr) }, SUCCESS);
        let info = unsafe { &*(info_ptr as *const abi::LobbyDetailsInfo) };
        assert_eq!(info.MaxMembers, 4);
        assert_eq!(info.AvailableSlots, 2);
        assert_eq!(info.bPresenceEnabled, 1);
        assert_eq!(info.bRTCRoomEnabled, 1);
        assert_eq!(info.bRejoinAfterKickRequiresInvite, 1);
        assert_eq!(info.bAllowJoinById, 1);
        unsafe { free(info_ptr) };

        // Internal flag lookup by key returns NOT_FOUND; game attr succeeds.
        let mut attr_ptr = 0usize;
        assert_eq!(
            unsafe {
                details_attr_by_key(
                    dh,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: c"\x01eos:rtc".as_ptr() as usize,
                    },
                    &mut attr_ptr,
                )
            },
            NOT_FOUND
        );
        assert_eq!(
            unsafe {
                details_attr_by_key(
                    dh,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: c"mode".as_ptr() as usize,
                    },
                    &mut attr_ptr,
                )
            },
            SUCCESS
        );
        unsafe { free(attr_ptr) };
        assert_eq!(
            unsafe {
                details_attr_by_index(
                    dh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                    &mut attr_ptr,
                )
            },
            SUCCESS
        );
        unsafe { free(attr_ptr) };
        assert_eq!(
            unsafe {
                details_attr_by_index(
                    dh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 1,
                    },
                    &mut attr_ptr,
                )
            },
            INVALID_PARAMETERS
        );

        // Member attributes and member info.
        assert_eq!(
            unsafe {
                details_member_attr_count(
                    dh,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: ids::puid(owner),
                    },
                )
            },
            1
        );
        assert_eq!(
            unsafe {
                details_member_attr_by_key(
                    dh,
                    &abi::TargetAttrKeyOptions {
                        ApiVersion: 1,
                        TargetUserId: ids::puid(owner),
                        AttrKey: c"ready".as_ptr(),
                    },
                    &mut attr_ptr,
                )
            },
            SUCCESS
        );
        unsafe { free(attr_ptr) };
        assert_eq!(
            unsafe {
                details_member_attr_by_index(
                    dh,
                    &abi::TargetAttrIndexOptions {
                        ApiVersion: 1,
                        TargetUserId: ids::puid(owner),
                        AttrIndex: 0,
                    },
                    &mut attr_ptr,
                )
            },
            SUCCESS
        );
        unsafe { free(attr_ptr) };
        assert_eq!(
            unsafe {
                details_member_attr_by_index(
                    dh,
                    &abi::TargetAttrIndexOptions {
                        ApiVersion: 1,
                        TargetUserId: ids::puid(owner),
                        AttrIndex: 3,
                    },
                    &mut attr_ptr,
                )
            },
            INVALID_PARAMETERS
        );

        let mut minfo_ptr = 0usize;
        assert_eq!(
            unsafe {
                details_member_info(
                    dh,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: ids::puid(guest),
                    },
                    &mut minfo_ptr,
                )
            },
            SUCCESS
        );
        unsafe { free(minfo_ptr) };
        assert_eq!(
            unsafe {
                details_member_info(
                    dh,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: 0xBAD,
                    },
                    &mut minfo_ptr,
                )
            },
            NOT_FOUND
        );

        unsafe { details_release(dh) };
    }

    #[test]
    fn notify_dispatches_all_member_status_codes() {
        let _guard = super::super::test_lock();
        use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
        static LAST_STATUS: AtomicI32 = AtomicI32::new(-1);
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn on_status(info: *const abi::LobbyMemberStatusInfo) {
            LAST_STATUS.store(unsafe { (*info).CurrentStatus }, Ordering::SeqCst);
            COUNT.fetch_add(1, Ordering::SeqCst);
        }
        let lid = unsafe { notify_member_status(0, 0, 1, on_status as *const () as usize) };
        let peer = peerparty_core::PeerId([0x43; 16]);
        for (status, expected) in [
            (MemberStatus::Joined, 0),
            (MemberStatus::Left, 1),
            (MemberStatus::Disconnected, 2),
            (MemberStatus::Kicked, 3),
            (MemberStatus::Promoted, 4),
            (MemberStatus::Closed, 5),
        ] {
            notify(&Event::MemberStatus {
                lobby: "status-lob".into(),
                member: peer,
                status,
            });
            assert_eq!(LAST_STATUS.load(Ordering::SeqCst), expected);
        }
        assert_eq!(COUNT.load(Ordering::SeqCst), 6);
        unsafe { remove_notify(0, lid) };
    }

    #[test]
    fn copy_by_invite_and_ui_event_return_details_without_deadlocking() {
        let _guard = super::super::test_lock();
        let peer = peerparty_core::PeerId([0x44; 16]);
        let mut l = Lobby::new(NS);
        l.id = "inv-lob-1".into();
        let (inv_id, ui_ev) = super::super::lock_sdk(&H, "eos.lobby.h")
            .invites
            .record("inv", l, peer);
        let c_id = std::ffi::CString::new(inv_id).unwrap();

        let mut h1 = 0usize;
        assert_eq!(
            unsafe {
                copy_by_invite(
                    0,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: c_id.as_ptr() as usize,
                    },
                    &mut h1,
                )
            },
            SUCCESS
        );
        assert_ne!(h1, 0);
        unsafe { details_release(h1) };

        let mut h2 = 0usize;
        assert_eq!(
            unsafe {
                copy_by_ui_event(
                    0,
                    &abi::UiEventIdOptions {
                        ApiVersion: 1,
                        UiEventId: ui_ev,
                    },
                    &mut h2,
                )
            },
            SUCCESS
        );
        assert_ne!(h2, 0);
        unsafe { details_release(h2) };

        let mut missing = 0x1234usize;
        assert_eq!(
            unsafe {
                copy_by_invite(
                    0,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: c"no-such-invite".as_ptr() as usize,
                    },
                    &mut missing,
                )
            },
            NOT_FOUND
        );
        assert_eq!(missing, 0);
    }

    #[test]
    fn drop_join_cancels_delivering_join_during_latency_window() {
        let _guard = super::super::test_lock();
        use std::sync::atomic::{AtomicI32, Ordering};

        static RESULT: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_done(info: *const abi::CompletionId) {
            RESULT.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }

        let id = "delivering-cancel-lobby".to_string();
        let token = {
            let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
            let token = h.next_delivery;
            h.next_delivery = h.next_delivery.wrapping_add(1);
            h.delivering.insert(
                token,
                (id.clone(), true, vec![(on_done as *const () as usize, 7)]),
            );
            h.held
                .insert(id.clone(), vec![Event::LobbyUpdated { lobby: id.clone() }]);
            token
        };

        drop_join(&id);
        super::super::run_later();
        assert_eq!(RESULT.load(Ordering::SeqCst), NOT_FOUND);
        let h = super::super::lock_sdk(&H, "eos.lobby.h");
        assert!(!h.delivering.contains_key(&token));
        assert!(!h.held.contains_key(&id));
    }

    #[test]
    fn connect_string_parse_and_hard_mute_exports() {
        let _guard = super::super::test_lock();
        for name in [
            "EOS_Lobby_GetConnectString",
            "EOS_Lobby_ParseConnectString",
            "EOS_Lobby_HardMuteMember",
        ] {
            assert!(resolve(name).is_some(), "missing {name}");
        }

        // Parse prefixed connect string into buffer, including LIMIT_EXCEEDED sizing.
        let opts = abi::LobbyParseConnectStringOptions {
            ApiVersion: 1,
            ConnectString: c"peerparty:lobby:abc-123".as_ptr(),
        };
        let mut small = [0 as c_char; 4];
        let mut len = 4u32;
        assert_eq!(
            unsafe { parse_connect_string(0, &opts, small.as_mut_ptr(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len, 8);
        let mut buf = [0 as c_char; 16];
        len = 16;
        assert_eq!(
            unsafe { parse_connect_string(0, &opts, buf.as_mut_ptr(), &mut len) },
            SUCCESS
        );
        assert_eq!(len, 8);
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
                .to_str()
                .unwrap(),
            "abc-123"
        );

        // Raw lobby IDs also parse cleanly; empty strings fail with INVALID_PARAMETERS.
        assert_eq!(parse_connect_lobby_id("raw-lobby-id"), Some("raw-lobby-id"));
        assert_eq!(parse_connect_lobby_id("peerparty:lobby:"), None);
        assert_eq!(parse_connect_lobby_id("   "), None);

        // Hard mute with null options completes with INVALID_PARAMETERS.
        use std::sync::atomic::{AtomicI32, Ordering};
        static MUTE_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_mute(info: *const abi::LobbyHardMuteMemberInfo) {
            MUTE_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }
        unsafe { hard_mute_member(0, std::ptr::null(), 1, on_mute as *const () as usize) };
        super::super::run_later();
        assert_eq!(MUTE_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
    }

    #[test]
    fn search_parameters_distinguish_comparison_ops_on_same_key() {
        let mut sh = 0usize;
        assert_eq!(
            unsafe {
                create_search(
                    0,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 10,
                    },
                    &mut sh,
                )
            },
            SUCCESS
        );
        let min_lvl = abi::AttributeData {
            ApiVersion: 1,
            Key: c"level".as_ptr(),
            Value: abi::AttrValue { AsInt64: 5 },
            ValueType: abi::ATTR_INT64,
        };
        let max_lvl = abi::AttributeData {
            ApiVersion: 1,
            Key: c"level".as_ptr(),
            Value: abi::AttrValue { AsInt64: 10 },
            ValueType: abi::ATTR_INT64,
        };
        let min_lvl_updated = abi::AttributeData {
            ApiVersion: 1,
            Key: c"LEVEL".as_ptr(),
            Value: abi::AttrValue { AsInt64: 8 },
            ValueType: abi::ATTR_INT64,
        };
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &min_lvl,
                        ComparisonOp: 3, // Ge
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &max_lvl,
                        ComparisonOp: 5, // Le
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &min_lvl_updated,
                        ComparisonOp: 3, // Ge
                    },
                )
            },
            SUCCESS
        );
        {
            let h = crate::eos::lock_sdk(&H, "eos.lobby.h");
            let filters = &h.search.searches[&sh].query.filters;
            assert_eq!(filters.len(), 2);
            assert!(filters.iter().any(|f| matches!(
                f,
                Filter::Attr {
                    op: Op::Ge,
                    value: Value::Int(8),
                    ..
                }
            )));
            assert!(filters.iter().any(|f| matches!(
                f,
                Filter::Attr {
                    op: Op::Le,
                    value: Value::Int(10),
                    ..
                }
            )));
        }
        assert_eq!(
            unsafe {
                search_remove_parameter(
                    sh,
                    &abi::RemoveParameterOptions {
                        ApiVersion: 1,
                        Key: c"level".as_ptr(),
                        ComparisonOp: 3, // Ge
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_remove_parameter(
                    sh,
                    &abi::RemoveParameterOptions {
                        ApiVersion: 1,
                        Key: c"level".as_ptr(),
                        ComparisonOp: 3, // Ge already removed
                    },
                )
            },
            NOT_FOUND
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.lobby.h").search.searches[&sh]
                .query
                .filters
                .len(),
            1
        );
        unsafe { search_release(sh) };
    }

    #[test]
    fn begin_join_coalesces_with_delivering_and_join_by_id_rejects_empty() {
        let _guard = super::super::test_lock();
        let id = "delivering-coalesce-lobby".to_string();
        let token = {
            let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
            let token = h.next_delivery;
            h.next_delivery = h.next_delivery.wrapping_add(1);
            h.delivering
                .insert(token, (id.clone(), true, vec![(1, 10)]));
            token
        };
        let mut started = 0;
        begin_join(id.clone(), 2, 20, || {
            started += 1;
            Ok(())
        });
        assert_eq!(started, 0);
        {
            let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
            assert_eq!(h.delivering[&token].2, vec![(1, 10), (2, 20)]);
            h.delivering.remove(&token);
        }

        // A failed pending delivery does not swallow a retry.
        let fail_id = "delivering-fail-retry-lobby".to_string();
        let fail_token = {
            let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
            let token = h.next_delivery;
            h.next_delivery = h.next_delivery.wrapping_add(1);
            h.delivering
                .insert(token, (fail_id.clone(), false, vec![(3, 30)]));
            token
        };
        let mut retried = 0;
        begin_join(fail_id.clone(), 4, 40, || {
            retried += 1;
            Ok(())
        });
        assert_eq!(retried, 1);
        {
            let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
            assert_eq!(h.delivering[&fail_token].2, vec![(3, 30)]);
            assert_eq!(h.joins[&fail_id], vec![(4, 40)]);
            h.delivering.remove(&fail_token);
            h.joins.remove(&fail_id);
            h.held.remove(&fail_id);
        }

        use std::sync::atomic::{AtomicI32, Ordering};
        static EMPTY_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_empty(info: *const abi::CompletionId) {
            EMPTY_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }
        let opts = abi::JoinLobbyByIdOptions {
            ApiVersion: 1,
            LobbyId: c"".as_ptr(),
            LocalUserId: 0,
        };
        unsafe { join_lobby_by_id(0, &opts, 1, on_empty as *const () as usize) };
        super::super::run_later();
        assert_eq!(EMPTY_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
    }
}
