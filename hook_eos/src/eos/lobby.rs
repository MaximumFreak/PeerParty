//! EOS Lobby, LobbySearch, LobbyDetails and LobbyModification on the LAN core's lobbies
//! (namespace "eos.lobby").
//!
//! Handles are PeerParty objects: a details handle is a snapshot of one lobby, a search
//! handle holds a query and its results, a modification handle is an edited copy of a
//! lobby plus the caller's member changes, applied by UpdateLobby.

use std::collections::HashMap;
use std::ffi::c_char;
use std::sync::LazyLock;
use peerparty_core::sync::traced::Mutex;

use peerparty_core::{
    Attr, Event, Filter, JoinResult, Lan, Lobby, LobbyError, MemberStatus, Permission, Value,
};

use super::abi::{self, result::*};
use super::ids::{self, intern, text};
use super::shared_handles::{
    AttrCopy, InviteQueue, NotifyRegistry, SearchStore, eos_count_fn, eos_fn, eos_notify_pair,
    eos_release, hand_out_details as insert_details, handle_key,
};
use super::{
    Kind, call, hand_out, lan, later, later_after, listeners, owned_str, release, trace,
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
    /// Lobby id -> its notifications (updates, member changes) held back while its join
    /// is in flight or its answer waits out JOIN_LATENCY: a game hears of the lobby
    /// only once its join has been answered, as from Epic.
    held: HashMap<String, Vec<Event>>,
    invites: InviteQueue,
}

static H: LazyLock<Mutex<Handles>> = LazyLock::new(|| Mutex::new("eos.lobby.h", Default::default()));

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
        "EOS_Lobby_CreateLobbySearch" => create_search as *const () as usize,
        "EOS_Lobby_CopyLobbyDetailsHandle" => copy_details_handle as *const () as usize,
        "EOS_Lobby_QueryInvites" => query_invites as *const () as usize,
        "EOS_Lobby_Attribute_Release" => free as *const () as usize,
        "EOS_Lobby_AddNotifyLobbyUpdateReceived" => notify_update as *const () as usize,
        "EOS_Lobby_AddNotifyLobbyMemberUpdateReceived" => notify_member_update as *const () as usize,
        "EOS_Lobby_AddNotifyLobbyMemberStatusReceived" => notify_member_status as *const () as usize,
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
        "EOS_LobbyModification_AddMemberAttribute" => mod_add_member_attribute as *const () as usize,
        "EOS_LobbyModification_RemoveMemberAttribute" => mod_remove_member_attribute as *const () as usize,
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
        "EOS_LobbyDetails_GetMemberAttributeCount" => details_member_attr_count as *const () as usize,
        "EOS_LobbyDetails_CopyMemberAttributeByIndex" => details_member_attr_by_index as *const () as usize,
        "EOS_LobbyDetails_CopyMemberAttributeByKey" => details_member_attr_by_key as *const () as usize,
        "EOS_LobbyDetails_CopyMemberInfo" => details_member_info as *const () as usize,
        "EOS_LobbyDetails_Release" => details_release as *const () as usize,
        "EOS_LobbyDetails_Info_Release" | "EOS_LobbyDetails_MemberInfo_Release" => free as *const () as usize,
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
        let (Some(lan), false) = (lan(), o.is_null()) else {
            return complete(cb, cd, NO_CONNECTION, "");
        };
        let o = unsafe { &*o };
        let v = o.ApiVersion;
        let Some(permission) = u8::try_from(o.PermissionLevel).ok().and_then(Permission::from_u8) else {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        };
        let mut spec = Lobby::new(NS);
        spec.max_members = o.MaxLobbyMembers.max(1);
        spec.permission = permission;
        spec.allow_invites = v < abi::CREATELOBBY_ALLOW_INVITES || o.bAllowInvites != 0;
        if v >= abi::CREATELOBBY_BUCKET {
            spec.bucket = unsafe { text(o.BucketId) }.unwrap_or_default();
        }
        spec.host_migration = v < abi::CREATELOBBY_DISABLE_MIGRATION || o.bDisableHostMigration == 0;
        if v >= abi::CREATELOBBY_LOBBY_ID {
            spec.id = unsafe { text(o.LobbyId) }.unwrap_or_default();
        }
        spec.join_by_id = v >= abi::CREATELOBBY_JOIN_BY_ID && o.bEnableJoinById != 0;
        // bEnableRTCRoom and LocalRTCOptions follow bDisableHostMigration (eos_lobby_types.h),
        // one version on: in an older struct they'd be read from past its end.
        let rtc = v >= abi::CREATELOBBY_RTC && o.bEnableRTCRoom != 0;
        if rtc {
            super::rtc::lobby_voice(o.LocalRTCOptions);
        }
        // What LobbyDetails_CopyInfo says back, on every member's PC: kept with the lobby.
        let rejoin = v >= abi::CREATELOBBY_JOIN_BY_ID && o.bRejoinAfterKickRequiresInvite != 0;
        for (key, on) in [(FLAG_PRESENCE, v >= abi::CREATELOBBY_PRESENCE && o.bPresenceEnabled != 0), (FLAG_RTC, rtc), (FLAG_REJOIN, rejoin)] {
            if on {
                peerparty_core::set_attr(&mut spec.attrs, Attr { key: key.into(), value: Value::Bool(true), public: true });
            }
        }
        match lan.create_lobby(spec) {
            Ok(l) => {
                if rtc {
                    super::rtc::lobby_voice_for(&l.id, o.LocalRTCOptions);
                }
                trace("EOS_Lobby_CreateLobby", || format!("v={v} id={} bucket={} max={}", l.id, l.bucket, l.max_members));
                complete(cb, cd, SUCCESS, &l.id)
            }
            Err(e) => complete(cb, cd, lobby_error(e), ""),
        }
    }
}

/// A join in flight that the game gave up on (it left, or destroyed, the lobby first):
/// the LAN won't answer it, so its calls are answered here, and nothing is held for it.
fn drop_join(id: &str) {
    let waiting = {
        let mut h = crate::sys::lock(&H);
        h.held.remove(id);
        h.joins.remove(id).unwrap_or_default()
    };
    for (cb, cd) in waiting {
        complete(cb, cd, NOT_FOUND, id);
    }
}

/// Starts a join (`start`), or adds the call to the one already in flight for `id`.
fn begin_join(id: String, cb: usize, cd: usize, start: impl FnOnce() -> Result<(), LobbyError>) {
    {
        let mut h = crate::sys::lock(&H);
        if let Some(waiting) = h.joins.get_mut(&id) {
            waiting.push((cb, cd));
            return;
        }
    }
    match start() {
        Ok(()) => {
            let mut h = crate::sys::lock(&H);
            h.joins.insert(id.clone(), vec![(cb, cd)]);
            h.held.insert(id, Vec::new());
        }
        Err(e) => complete(cb, cd, lobby_error(e), &id),
    }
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
        unsafe { (text((*o).LobbyId).unwrap_or_default(), ids::peer_of_puid((*o).TargetUserId)) }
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
            .then(|| H.lock().details.get(&unsafe { (*o).LobbyDetailsHandle }).map(|l| (**l).clone()))
            .flatten();
        let (Some(lan), Some(target)) = (lan(), target) else {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        };
        trace("EOS_Lobby_JoinLobby", || format!("{} owner={}", target.id, target.owner));
        let id = target.id.clone();
        begin_join(id, cb, cd, || lan.join(&target));
    };
    join_lobby_by_id(_h: usize, o: *const abi::JoinLobbyByIdOptions, cd: usize, cb: usize) => {
        let id = (!o.is_null()).then(|| unsafe { text((*o).LobbyId) }).flatten();
        let (Some(lan), Some(id)) = (lan(), id) else {
            return complete(cb, cd, INVALID_PARAMETERS, "");
        };
        begin_join(id.clone(), cb, cd, || lan.join_by_id(NS, &id));
    };
    promote_member(_h: usize, o: *const abi::MemberActionOptions, cd: usize, cb: usize) => {
        unsafe { member_action(o, cd, cb, |l, id, t| l.promote(id, t)) }
    };
    kick_member(_h: usize, o: *const abi::MemberActionOptions, cd: usize, cb: usize) => {
        unsafe { member_action(o, cd, cb, |l, id, t| l.kick(id, t)) }
    };
    query_invites(_h: usize, o: *const abi::LocalUserOptions, cd: usize, cb: usize) => {
        let local = if o.is_null() { 0 } else { unsafe { (*o).LocalUserId } };
        NotifyRegistry::complete_local_user(cb, cd, local);
    };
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
    mod_release(h) => { crate::sys::lock(&H).mods.remove(&h); };
    search_release(h) => { crate::sys::lock(&H).search.release(h); };
    details_release(h) => { crate::sys::lock(&H).details.remove(&h); };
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
    let (Event::LobbyUpdated { lobby } | Event::MemberUpdated { lobby, .. } | Event::MemberStatus { lobby, .. }) = ev else {
        return false;
    };
    match crate::sys::lock(&H).held.get_mut(lobby) {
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
                let mut h = crate::sys::lock(&H);
                let Some((handle, cb, cd, ())) = h.search.finds.remove(search) else {
                    return;
                };
                if let Some(s) = h.search.searches.get_mut(&handle) {
                    s.results = results.clone();
                    s.searching = false;
                }
                (cb, cd)
            };
            trace("EOS_LobbySearch_Find(done)", || format!("{} results", results.len()));
            let info = abi::Completion {
                ResultCode: SUCCESS,
                ClientData: done.1,
            };
            unsafe { call(done.0, &info) };
        }
        Event::JoinDone { lobby, result } => {
            let Some(waiting) = crate::sys::lock(&H).joins.remove(lobby) else {
                return;
            };
            trace("EOS_Lobby_JoinLobby(done)", || {
                format!("{lobby} {result:?} ({} call(s))", waiting.len())
            });
            let (code, id) = (join_result(*result), intern(lobby) as usize);
            let (lobby, joined) = (lobby.clone(), *result == JoinResult::Ok);
            later_after(JOIN_LATENCY, move || {
                for (cb, cd) in waiting {
                    let info = abi::CompletionId {
                        ResultCode: code,
                        ClientData: cd,
                        Id: id,
                    };
                    unsafe { call(cb, &info) };
                }
                // Then what happened in the lobby meanwhile, in order.
                let held = crate::sys::lock(&H).held.remove(&lobby).unwrap_or_default();
                if joined {
                    for ev in &held {
                        notify(ev);
                    }
                }
            });
        }
        Event::LobbyUpdated { lobby } => {
            for (f, cd) in listeners(Kind::LobbyUpdate, None) {
                let info = abi::LobbyUpdateInfo {
                    ClientData: cd,
                    LobbyId: intern(lobby),
                };
                unsafe { call(f, &info) };
            }
        }
        Event::MemberUpdated { lobby, member } => {
            for (f, cd) in listeners(Kind::LobbyMemberUpdate, None) {
                let info = abi::LobbyMemberUpdateInfo {
                    ClientData: cd,
                    LobbyId: intern(lobby),
                    TargetUserId: ids::puid(*member),
                };
                unsafe { call(f, &info) };
            }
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
            trace("LobbyMemberStatus", || format!("{lobby} {member} {status:?}"));
            for (f, cd) in listeners(Kind::LobbyMemberStatus, None) {
                let info = abi::LobbyMemberStatusInfo {
                    ClientData: cd,
                    LobbyId: intern(lobby),
                    TargetUserId: ids::puid(*member),
                    CurrentStatus: code,
                };
                unsafe { call(f, &info) };
            }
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
    let (invite_id, ui_event) = crate::sys::lock(&H).invites.record("peerparty-invite-", lobby.clone(), from);
    let Some(me) = lan().map(|l| l.me()) else {
        return;
    };
    let (local, sender) = (ids::puid(me), ids::puid(from));
    trace("LobbyInvite", || format!("{invite_id} lobby={} from={from}", lobby.id));
    let decision = crate::invite::decision(from, connect, Some(&lobby));
    for (f, cd) in listeners(Kind::LobbyInviteReceived, None).into_iter().filter(|_| decision.received()) {
        let info = abi::LobbyInviteReceivedInfo {
            ClientData: cd,
            InviteId: intern(&invite_id),
            LocalUserId: local,
            TargetUserId: sender,
        };
        unsafe { call(f, &info) };
    }
    if !decision.accept() {
        return;
    }
    let accepted = listeners(Kind::LobbyInviteAccepted, None);
    if !accepted.is_empty() {
        for (f, cd) in accepted {
            let info = abi::LobbyInviteAcceptedInfo {
                ClientData: cd,
                InviteId: intern(&invite_id),
                LocalUserId: local,
                TargetUserId: sender,
                LobbyId: intern(&lobby.id),
            };
            unsafe { call(f, &info) };
        }
        return;
    }
    for (f, cd) in listeners(Kind::JoinLobbyAccepted, None) {
        let info = abi::JoinLobbyAcceptedInfo {
            ClientData: cd,
            LocalUserId: local,
            UiEventId: ui_event,
        };
        unsafe { call(f, &info) };
    }
}

fn hand_out_details(lobby: Lobby, out: *mut usize) -> i32 {
    unsafe { insert_details(&mut crate::sys::lock(&H).details, lobby, out) }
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
        let r = crate::sys::lock(&H).invites.reject(&id);
        complete(cb, cd, r, &id);
    };
    invite_id_by_index(_h: usize, o: *const abi::IndexOptions, buf: *mut c_char, len: *mut i32) -> i32 => {
        unsafe { crate::sys::lock(&H).invites.copy_id_by_index(o, buf, len) }
    };
    copy_by_invite(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let id = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        match crate::sys::lock(&H).invites.by_invite_id(&id) {
            Some(l) => hand_out_details(l, out),
            None => NOT_FOUND,
        }
    };
    copy_by_ui_event(_h: usize, o: *const abi::UiEventIdOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let ev = unsafe { (*o).UiEventId };
        match crate::sys::lock(&H).invites.by_ui_event(ev) {
            Some(l) => hand_out_details(l, out),
            None => NOT_FOUND,
        }
    };
}

// ---- modification ----

fn with_mod(handle: usize, f: impl FnOnce(&mut ModObj) -> i32) -> i32 {
    match crate::sys::lock(&H).mods.get_mut(&handle) {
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
        crate::sys::lock(&H).mods.insert(k, m);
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
                let h = crate::sys::lock(&H);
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

fn filter_key(f: &Filter) -> Option<&str> {
    match f {
        Filter::Attr { key, .. } => Some(key),
        Filter::Bucket { .. } => Some("bucket"),
        Filter::MinMembers(_) => Some("mincurrentmembers"),
        Filter::MinSlots(_) => Some("minslotsavailable"),
    }
}

eos_fn! {
    create_search(_h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        unsafe { crate::sys::lock(&H).search.create(NS, o, out) }
    };
    search_set_lobby_id(h: usize, o: *const abi::PtrOptions) -> i32 => {
        let id = (!o.is_null()).then(|| unsafe { text((*o).Value as *const c_char) }).flatten();
        crate::sys::lock(&H).search.set_id(h, id)
    };
    search_set_target(h: usize, o: *const abi::PtrOptions) -> i32 => {
        unsafe { crate::sys::lock(&H).search.set_target(h, o) }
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
        crate::sys::lock(&H).search.with_mut(h, |s| {
            let k = filter_key(&filter).map(|k| k.to_ascii_lowercase());
            s.query.filters.retain(|f| filter_key(f).map(|x| x.to_ascii_lowercase()) != k);
            s.query.filters.push(filter);
            SUCCESS
        })
    };
    search_remove_parameter(h: usize, o: *const abi::RemoveParameterOptions) -> i32 => {
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        crate::sys::lock(&H).search.with_mut(h, |s| {
            let before = s.query.filters.len();
            s.query.filters.retain(|f| !filter_key(f).is_some_and(|x| x.eq_ignore_ascii_case(&k)));
            if s.query.filters.len() == before { NOT_FOUND } else { SUCCESS }
        })
    };
    search_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let n = unsafe { (*o).Value };
        if n == 0 || n > 200 { return INVALID_PARAMETERS; }
        crate::sys::lock(&H).search.with_mut(h, |s| { s.query.max_results = n; SUCCESS })
    };
    search_find(h: usize, _o: usize, cd: usize, cb: usize) => {
        let Some(lan) = lan() else {
            return later(move || unsafe { call(cb, &abi::Completion { ResultCode: NO_CONNECTION, ClientData: cd }) });
        };
        let query = {
            let mut hs = crate::sys::lock(&H);
            match hs.search.searches.get_mut(&h) {
                Some(s) if s.searching => Err(ALREADY_PENDING),
                Some(s) => {
                    // Exactly one of: a lobby id, a member, or attribute parameters.
                    let modes = s.query.lobby_id.is_some() as u8
                        + s.query.member.is_some() as u8
                        + (!s.query.filters.is_empty()) as u8;
                    if modes != 1 {
                        Err(INVALID_PARAMETERS)
                    } else {
                        s.searching = true;
                        s.results.clear();
                        Ok(s.query.clone())
                    }
                }
                None => Err(INVALID_PARAMETERS),
            }
        };
        match query {
            Ok(q) => {
                trace("EOS_LobbySearch_Find", || format!("{q:?}"));
                let id = lan.search(q);
                crate::sys::lock(&H).search.finds.insert(id, (h, cb, cd, ()));
            }
            Err(r) => later(move || unsafe { call(cb, &abi::Completion { ResultCode: r, ClientData: cd }) }),
        }
    };
    search_copy_result(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let mut hs = crate::sys::lock(&H);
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
    match crate::sys::lock(&H).details.get(&h) {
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
    invite_count(_h, _o) -> u32 => crate::sys::lock(&H).invites.count();
    search_count(h, _o) -> u32 => crate::sys::lock(&H).search.count(h);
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
    use super::*;
    use super::super::shared_handles::MAX_INVITES;

    /// A second JoinLobby for a lobby already being joined waits on the same join (it
    /// used to replace the first call's callback, which then never came), and the
    /// lobby's notifications are held until the join is answered.
    #[test]
    fn joins_in_flight_hold_their_lobbys_notifications() {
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
        assert_eq!(crate::sys::lock(&H).joins[&id], vec![(1, 10), (2, 20)]);
        let ev = Event::MemberStatus { lobby: id.clone(), member: peerparty_core::PeerId([4; 16]), status: MemberStatus::Joined };
        assert!(hold(&ev));
        assert!(!hold(&Event::LobbyUpdated { lobby: "another".into() }));
        assert_eq!(crate::sys::lock(&H).held[&id], vec![ev]);
        // Given up on (left before the answer): nothing stays held or waiting.
        {
            let mut h = crate::sys::lock(&H);
            h.joins.get_mut(&id).unwrap().clear();
        }
        drop_join(&id);
        assert!(!crate::sys::lock(&H).joins.contains_key(&id) && !crate::sys::lock(&H).held.contains_key(&id));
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
}
