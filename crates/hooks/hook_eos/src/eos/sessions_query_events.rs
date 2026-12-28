//! EOS Sessions invites, search, details, active sessions, notifications, and LAN events.

use std::ffi::{CString, c_char};

use peerparty_core::{Attr, Event, Filter, JoinResult, Lan, Lobby, Op, Value};

use super::super::abi::{self, result::*};
use super::super::ids::{self, intern, text};
use super::super::shared_handles::{
    AttrCopy, NotifyRegistry, eos_count_fn, eos_fn, eos_notify_pair, eos_release,
    hand_out_details_fifo, handle_key,
};
use super::super::{
    Kind, call, for_each_listener, hand_out, lan, later_after, owned_str, release, trace,
};
use super::{
    ActiveInfo, DetailsInfo, H, InviteAcceptedInfo, InviteReceivedInfo, JoinAcceptedInfo, KEY_HOST,
    KEY_JIP, NS, NameAndUser, PendingJoin, RejectInviteOptions, RemoveParameterOptions,
    SESSION_INVALID, SESSION_NOT_ALLOWED, SESSION_TOO_MANY_PLAYERS, SendInviteOptions, Session,
    Settings, done, hidden, is_hidden, name_of, ptr_text, registered, session_id, state,
};

// ---- invites & queries ----

/// A LAN invite to a session: the game hears it was received, then it is accepted once
/// the player accepts it (as lobby invites are).
fn receive_invite(from: peerparty_core::PeerId, connect: &str, lobby: Lobby) {
    let (invite_id, ui_event) =
        super::super::lock_sdk(&H, "eos.sessions.h").record_invite(lobby.clone(), from);
    let Some(me) = lan().map(|l| l.me()) else {
        return;
    };
    let (local, sender) = (ids::puid(me), ids::puid(from));
    trace("SessionInvite", || {
        format!("{invite_id} session={} from={from}", lobby.id)
    });
    let decision = crate::invite::decision(from, connect, Some(&lobby));
    if decision.received() {
        for_each_listener(Kind::SessionInviteReceived, None, |f, cd| {
            let info = InviteReceivedInfo {
                ClientData: cd,
                LocalUserId: local,
                TargetUserId: sender,
                InviteId: intern(&invite_id),
            };
            // SAFETY: `f` is a registered `SessionInviteReceived` listener.
            unsafe { call(f, &info) };
        });
    }
    if !decision.accept() {
        return;
    }
    if for_each_listener(Kind::SessionInviteAccepted, None, |f, cd| {
        let info = InviteAcceptedInfo {
            ClientData: cd,
            SessionId: intern(&lobby.id),
            LocalUserId: local,
            TargetUserId: sender,
            InviteId: intern(&invite_id),
        };
        // SAFETY: `f` is a registered `SessionInviteAccepted` listener.
        unsafe { call(f, &info) };
    }) {
        return;
    }
    for_each_listener(Kind::JoinSessionAccepted, None, |f, cd| {
        let info = JoinAcceptedInfo {
            ClientData: cd,
            LocalUserId: local,
            UiEventId: ui_event,
        };
        // SAFETY: `f` is a registered `JoinSessionAccepted` listener.
        unsafe { call(f, &info) };
    });
}

pub(super) fn hand_out_details(l: Lobby, out: *mut usize) -> i32 {
    let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
    let h = &mut *h;
    // SAFETY: `hand_out_details_fifo` validates `out` before dereferencing.
    unsafe {
        crate::eos::shared_handles::hand_out_details_fifo(
            &mut h.details,
            &mut h.details_order,
            l,
            out,
        )
    }
}

eos_fn! {
    pub(super) send_invite(_h: usize, o: *const SendInviteOptions, cd: usize, cb: usize) => {
        let (name, target) = if o.is_null() {
            (None, None)
        } else {
            // SAFETY: `o` is checked non-null above; `SessionName` is an optional C string.
            unsafe { (name_of((*o).SessionName), ids::peer_of_puid((*o).TargetUserId)) }
        };
        let lobby = name.and_then(|n| session_id(&n)).and_then(|id| lan()?.lobby(&id));
        let r = match (lan(), lobby, target) {
            (Some(l), Some(lobby), Some(t)) if l.invite(Some(t), "", Some(&lobby)) > 0 => SUCCESS,
            (_, None, _) => NOT_FOUND,
            _ => INVALID_PARAMETERS,
        };
        done(cb, cd, r);
    };
    pub(super) reject_invite(_h: usize, o: *const RejectInviteOptions, cd: usize, cb: usize) => {
        // SAFETY: `o` is checked non-null before reading `InviteId` as an optional C string.
        let id = (!o.is_null()).then(|| unsafe { text((*o).InviteId) }).flatten().unwrap_or_default();
        let r = super::super::lock_sdk(&H, "eos.sessions.h").invites.reject(&id);
        done(cb, cd, r);
    };
    pub(super) query_invites(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        // SAFETY: `o` is checked non-null above.
        let local = if o.is_null() { 0 } else { unsafe { (*o).Value } };
        NotifyRegistry::complete_local_user(cb, cd, local);
    };
    pub(super) invite_id_by_index(_h: usize, o: *const abi::IndexOptions, buf: *mut c_char, len: *mut i32) -> i32 => {
        // SAFETY: `copy_id_by_index` validates `o`, `buf`, and `len` per EOS ABI contract.
        unsafe { super::super::lock_sdk(&H, "eos.sessions.h").invites.copy_id_by_index(o, buf, len) }
    };
    pub(super) copy_by_invite(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above.
        let id = unsafe { ptr_text(o) }.unwrap_or_default();
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        let h = &mut *h;
        match h.invites.by_invite_id(&id) {
            // SAFETY: `out` is checked non-null above.
            Some(l) => unsafe {
                hand_out_details_fifo(&mut h.details, &mut h.details_order, l, out)
            },
            None => NOT_FOUND,
        }
    };
    pub(super) copy_by_ui_event(_h: usize, o: *const abi::UiEventIdOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above.
        let ev = unsafe { (*o).UiEventId };
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        let h = &mut *h;
        match h.invites.by_ui_event(ev) {
            // SAFETY: `out` is checked non-null above.
            Some(l) => unsafe {
                hand_out_details_fifo(&mut h.details, &mut h.details_order, l, out)
            },
            None => NOT_FOUND,
        }
    };
    pub(super) copy_for_presence(_h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        let id = super::super::lock_sdk(&H, "eos.sessions.h").sessions.values().find(|s| s.presence).map(|s| s.id.clone());
        match id.and_then(|id| lan()?.lobby(&id)) {
            Some(l) => hand_out_details(l, out),
            None => NOT_FOUND,
        }
    };
    pub(super) is_user_in_session(_h: usize, o: *const NameAndUser) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above; `SessionName` is an optional C string.
        let Some(name) = (unsafe { name_of((*o).SessionName) }) else {
            return INVALID_PARAMETERS;
        };
        // SAFETY: `o` is checked non-null above.
        let user = ids::peer_of_puid(unsafe { (*o).TargetUserId });
        let l = session_id(&name).and_then(|id| lan()?.lobby(&id));
        match (l, user) {
            (Some(l), Some(u)) if l.member(u).is_some() || with_players(&l, |ps| ps.contains(&u)) => SUCCESS,
            (None, _) => SESSION_INVALID,
            _ => NOT_FOUND,
        }
    };
    pub(super) dump_state(_h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let name = unsafe { ptr_text(o) }.unwrap_or_default();
        match session_id(&name).and_then(|id| lan()?.lobby(&id)) {
            Some(l) => { crate::log!("eos-lan session {name}: {l:?}"); SUCCESS }
            None => NOT_FOUND,
        }
    };
}

// ---- search ----

fn filter_matches(f: &Filter, key: &str, op: Op) -> bool {
    super::super::shared_handles::filter_matches(f, key, op, "nonemptyonly")
}

eos_fn! {
    pub(super) create_search(_h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        // SAFETY: `SearchStore::create` validates `o` and `out` before dereferencing.
        unsafe { super::super::lock_sdk(&H, "eos.sessions.h").search.create(NS, o, out) }
    };
    pub(super) search_set_parameter(h: usize, o: *const abi::SetParameterOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Parameter`.
        let Some(a) = (!o.is_null()).then(|| unsafe { AttrCopy::read((*o).Parameter, abi::VISIBILITY_PUBLIC) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        // SAFETY: `o` was verified non-null above.
        let op = AttrCopy::op(unsafe { (*o).ComparisonOp });
        let as_int = |v: &Value| match v {
            Value::Int(i) => *i,
            Value::Double(d) => *d as i64,
            Value::Bool(b) => *b as i64,
            _ => 0,
        };
        let filter = if a.key.eq_ignore_ascii_case("bucket") {
            Filter::Bucket { op, value: a.value.text() }
        } else if a.key.eq_ignore_ascii_case("minslotsavailable") {
            Filter::MinSlots(as_int(&a.value))
        } else if a.key.eq_ignore_ascii_case("nonemptyonly") {
            Filter::MinMembers(1)
        } else if a.key.eq_ignore_ascii_case("emptyonly") {
            // Every session has its host in it.
            return super::super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |_| SUCCESS);
        } else {
            Filter::Attr { key: a.key.clone(), op, value: a.value }
        };
        const MAX_SEARCH_FILTERS: usize = 64;
        let key = a.key;
        super::super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |s| {
            s.query.filters.retain(|f| !filter_matches(f, &key, op));
            if s.query.filters.len() >= MAX_SEARCH_FILTERS {
                return LIMIT_EXCEEDED;
            }
            s.query.filters.push(filter);
            SUCCESS
        })
    };
    pub(super) search_remove_parameter(h: usize, o: *const RemoveParameterOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Key` as an optional C string.
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        // SAFETY: `o` was verified non-null above.
        let op = AttrCopy::op(unsafe { (*o).ComparisonOp });
        super::super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |s| {
            let before = s.query.filters.len();
            s.query.filters.retain(|f| !filter_matches(f, &k, op));
            if s.query.filters.len() == before { NOT_FOUND } else { SUCCESS }
        })
    };
    pub(super) search_set_id(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        super::super::lock_sdk(&H, "eos.sessions.h").search.set_id(h, unsafe { ptr_text(o) })
    };
    pub(super) search_set_target(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `SearchStore::set_target` checks `o` for null before dereferencing.
        unsafe { super::super::lock_sdk(&H, "eos.sessions.h").search.set_target(h, o) }
    };
    pub(super) search_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let n = unsafe { (*o).Value };
        super::super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |s| { s.query.max_results = n.clamp(1, 200); SUCCESS })
    };
    pub(super) search_find(h: usize, _o: usize, cd: usize, cb: usize) => {
        let Some(lan) = lan() else { return done(cb, cd, NO_CONNECTION); };
        let query_and_specific = {
            let mut hs = super::super::lock_sdk(&H, "eos.sessions.h");
            match hs.search.searches.get_mut(&h) {
                Some(s) if s.searching => Err(ALREADY_PENDING),
                Some(s) => {
                    s.searching = true;
                    s.results.clear();
                    let query = s.query.clone();
                    // A search for one session or player that finds nothing is NotFound.
                    let specific = query.lobby_id.is_some() || query.member.is_some();
                    Ok((query, specific))
                }
                None => Err(INVALID_PARAMETERS),
            }
        };
        let err = match query_and_specific {
            Ok((query, specific)) => {
                let search = lan.search(query);
                let evicted = super::super::lock_sdk(&H, "eos.sessions.h")
                    .search
                    .record_find(search, (h, cb, cd, specific));
                if let Some((_, ecb, ecd, _)) = evicted {
                    done(ecb, ecd, LIMIT_EXCEEDED);
                }
                None
            }
            Err(r) => Some(r),
        };
        if let Some(r) = err {
            done(cb, cd, r);
        }
    };
    pub(super) search_copy(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        let mut hs = super::super::lock_sdk(&H, "eos.sessions.h");
        let hs = &mut *hs;
        // SAFETY: `o` is checked non-null above.
        match unsafe { hs.search.get_result(h, o, NOT_FOUND) } {
            // SAFETY: `out` is checked non-null above.
            Ok(l) => unsafe {
                hand_out_details_fifo(&mut hs.details, &mut hs.details_order, l, out)
            },
            Err(code) => code,
        }
    };
}

// ---- details & active sessions ----

fn with_details<R>(h: usize, missing: R, f: impl FnOnce(&Lobby) -> R) -> R {
    let l = super::super::lock_sdk(&H, "eos.sessions.h")
        .details
        .get(&h)
        .map(|l| (**l).clone());
    match l {
        Some(l) => f(&l),
        None => missing,
    }
}

fn with_details_ref<R>(h: usize, missing: R, f: impl FnOnce(&Lobby) -> R) -> R {
    let guard = super::super::lock_sdk(&H, "eos.sessions.h");
    match guard.details.get(&h) {
        Some(l) => f(l),
        None => missing,
    }
}

pub(super) fn resolve_host_address(
    configured: Option<String>,
    remote: bool,
    is_me: Option<bool>,
    own_vip: Option<std::net::Ipv4Addr>,
    peer_vip: Option<std::net::Ipv4Addr>,
    game_addr: Option<std::net::IpAddr>,
) -> String {
    if let Some(a) =
        configured.filter(|a| !(remote && peerparty_core::inet::redact::has_address(a)))
    {
        return a;
    }
    match is_me {
        None => "127.0.0.1".into(),
        Some(true) => own_vip.map_or_else(|| "127.0.0.1".into(), |ip| ip.to_string()),
        Some(false) => peer_vip
            .map(std::net::IpAddr::V4)
            .or(game_addr)
            .map_or_else(|| "127.0.0.1".into(), |ip| ip.to_string()),
    }
}

/// Where to reach a session's host: what it set, else its virtual or LAN IP.
fn host_address(l: &Lobby) -> String {
    let lan = lan();
    // A host across the internet: the address its game set is no use here and may be
    // its own (even public) IP, which games show; it gets the stand-in instead.
    let remote = lan.is_some_and(|lan| l.owner != lan.me() && lan.peer_is_internet(l.owner));
    let vlan_active = crate::net::vlan::active();
    let is_me = lan.map(|lan| l.owner == lan.me());
    let own_vip = if vlan_active && is_me == Some(true) {
        crate::net::vlan::own_virtual_ip()
    } else {
        None
    };
    let peer_vip = if vlan_active && is_me == Some(false) {
        crate::net::vlan::vlan_ip_for_peer(l.owner)
    } else {
        None
    };
    let game_addr = lan.and_then(|lan| {
        if l.owner == lan.me() {
            None
        } else {
            lan.game_address(l.owner)
        }
    });
    resolve_host_address(
        hidden(l, KEY_HOST),
        remote,
        is_me,
        own_vip,
        peer_vip,
        game_addr,
    )
}

fn hand_out_info(l: &Lobby) -> (DetailsInfo, Settings, Vec<CString>) {
    let mut keep = Vec::new();
    let settings = Settings {
        ApiVersion: 4,
        BucketId: owned_str(&mut keep, &l.bucket),
        NumPublicConnections: l.max_members,
        bAllowJoinInProgress: hidden(l, KEY_JIP).is_none_or(|v| v != "0") as i32,
        PermissionLevel: l.permission as i32,
        bInvitesAllowed: l.allow_invites as i32,
        bSanctionsEnabled: 0,
        AllowedPlatformIds: std::ptr::null(),
        AllowedPlatformIdsCount: 0,
    };
    let taken = with_players(l, |ps| ps.len()).max(1) as u32;
    let info = DetailsInfo {
        ApiVersion: 2,
        SessionId: owned_str(&mut keep, &l.id),
        HostAddress: owned_str(&mut keep, &host_address(l)),
        NumOpenPublicConnections: l.max_members.saturating_sub(taken),
        Settings: std::ptr::null(),
        OwnerUserId: ids::puid(l.owner),
        OwnerServerClientId: std::ptr::null(),
    };
    (info, settings, keep)
}

struct InfoBlock {
    info: DetailsInfo,
    settings: Settings,
}

fn hand_out_details_info(l: &Lobby) -> usize {
    let (info, settings, keep) = hand_out_info(l);
    let p = hand_out(InfoBlock { info, settings }, keep) as *mut InfoBlock;
    // SAFETY: `hand_out` returned a freshly allocated, properly aligned `InfoBlock`.
    unsafe {
        (*p).info.Settings = &(*p).settings;
        &(*p).info as *const DetailsInfo as usize
    }
}

#[cfg(test)]
pub(super) fn visible(l: &Lobby) -> Vec<Attr> {
    l.attrs
        .iter()
        .filter(|a| !is_hidden(&a.key))
        .cloned()
        .collect()
}

fn hand_out_attr(a: &Attr) -> usize {
    // EOS_SAAT_Advertise (1) for what searchers see.
    AttrCopy::hand_out(a, a.public as i32)
}

fn active(h: usize) -> Option<(String, Lobby)> {
    let name = super::super::lock_sdk(&H, "eos.sessions.h")
        .actives
        .get(&h)
        .map(|n| (**n).clone())?;
    let l = session_id(&name).and_then(|id| lan()?.lobby(&id))?;
    Some((name, l))
}

#[cfg(test)]
pub(super) fn resolve_players(
    l: &Lobby,
    is_owner: bool,
    local_shadow: Option<&Vec<peerparty_core::PeerId>>,
) -> Vec<peerparty_core::PeerId> {
    if is_owner {
        return registered(l);
    }
    local_shadow.cloned().unwrap_or_else(|| registered(l))
}

fn with_players<R>(l: &Lobby, f: impl FnOnce(&[peerparty_core::PeerId]) -> R) -> R {
    let is_owner = lan().is_some_and(|lan| lan.is_owner(&l.id));
    if is_owner {
        return f(&registered(l));
    }
    let h = super::super::lock_sdk(&H, "eos.sessions.h");
    match h.registered.get(&l.id) {
        Some(shadow) => f(shadow),
        None => {
            drop(h);
            f(&registered(l))
        }
    }
}

eos_count_fn! {
    pub(super) invite_count(_h, _o) -> u32 => super::super::lock_sdk(&H, "eos.sessions.h").invites.count();
    pub(super) search_count(h, _o) -> u32 => super::super::lock_sdk(&H, "eos.sessions.h").search.count(h);
    pub(super) details_attr_count(h, _o) -> u32 => with_details_ref(h, 0, |l| l.attrs.iter().filter(|a| !is_hidden(&a.key)).count() as u32);
    pub(super) active_player_count(h, _o) -> u32 => active(h).map_or(0, |(_, l)| with_players(&l, |ps| ps.len()) as u32);
}

eos_fn! {
    pub(super) details_copy_info(h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        let p = with_details(h, 0, hand_out_details_info);
        if p == 0 { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = p };
        SUCCESS
    };
    pub(super) details_attr_by_index(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if o.is_null() || out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above.
        let i = unsafe { (*o).Value } as usize;
        match with_details_ref(h, None, |l| l.attrs.iter().filter(|a| !is_hidden(&a.key)).nth(i).map(hand_out_attr)) {
            Some(p) => {
                // SAFETY: `out` is checked non-null above.
                unsafe { *out = p };
                SUCCESS
            }
            None => NOT_FOUND,
        }
    };
    pub(super) details_attr_by_key(h: usize, o: *const abi::KeyOptions, out: *mut usize) -> i32 => {
        if o.is_null() || out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; `Key` is read as an optional C string.
        let Some(k) = (unsafe { text((*o).Key) }) else { return INVALID_PARAMETERS; };
        match with_details_ref(h, None, |l| l.attrs.iter().find(|a| !is_hidden(&a.key) && a.key.eq_ignore_ascii_case(&k)).map(hand_out_attr)) {
            Some(p) => {
                // SAFETY: `out` is checked non-null above.
                unsafe { *out = p };
                SUCCESS
            }
            None => NOT_FOUND,
        }
    };
    pub(super) copy_active(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(name) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        if session_id(&name).is_none() { return NOT_FOUND; }
        let a = Box::new(name);
        let k = handle_key(&*a);
        const MAX_ACTIVE_HANDLES: usize = 256;
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        let h = &mut *h;
        crate::util::baas::bounded_fifo_insert(
            &mut h.actives,
            &mut h.actives_order,
            k,
            a,
            MAX_ACTIVE_HANDLES,
            false,
        );
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = k };
        SUCCESS
    };
    pub(super) active_copy_info(h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        let (Some((name, l)), Some(lan)) = (active(h), lan()) else { return INVALID_PARAMETERS; };
        let (details, settings, mut keep) = hand_out_info(&l);
        struct Block {
            info: ActiveInfo,
            details: DetailsInfo,
            settings: Settings,
        }
        let info = ActiveInfo {
            ApiVersion: 1,
            SessionName: owned_str(&mut keep, &name),
            LocalUserId: ids::puid(lan.me()),
            State: state(&l),
            SessionDetails: std::ptr::null(),
        };
        let p = hand_out(Block { info, details, settings }, keep) as *mut Block;
        // SAFETY: `hand_out` returned a freshly allocated `Block`; `out` was checked non-null.
        unsafe {
            (*p).details.Settings = &(*p).settings;
            (*p).info.SessionDetails = &(*p).details;
            *out = &(*p).info as *const ActiveInfo as usize;
        }
        SUCCESS
    };
    pub(super) active_player_by_index(h: usize, o: *const abi::U32Options) -> usize => {
        if o.is_null() { return 0; }
        // SAFETY: `o` is checked non-null above.
        let i = unsafe { (*o).Value } as usize;
        active(h).and_then(|(_, l)| with_players(&l, |ps| ps.get(i).copied())).map_or(0, ids::puid)
    };
}

eos_release! {
    pub(super) free(p) => release(p);
    pub(super) mod_release(h) => {
        let mut st = super::super::lock_sdk(&H, "eos.sessions.h");
        if st.mods.remove(&h).is_some() {
            st.mods_order.retain(|&x| x != h);
        }
    };
    pub(super) search_release(h) => { super::super::lock_sdk(&H, "eos.sessions.h").search.release(h); };
    pub(super) details_release(h) => {
        let mut st = super::super::lock_sdk(&H, "eos.sessions.h");
        if st.details.remove(&h).is_some() {
            st.details_order.retain(|&x| x != h);
        }
    };
    pub(super) active_release(h) => {
        let mut st = super::super::lock_sdk(&H, "eos.sessions.h");
        if st.actives.remove(&h).is_some() {
            st.actives_order.retain(|&x| x != h);
        }
    };
}

// ---- notifications ----

eos_notify_pair! {
    remove: pub(super) remove_notify;
    pub(super) notify_invite_received => Kind::SessionInviteReceived,
    pub(super) notify_invite_accepted => Kind::SessionInviteAccepted,
    pub(super) notify_join_accepted => Kind::JoinSessionAccepted,
    pub(super) notify_never => Kind::Never,
}

// ---- LAN events ----

pub fn on_event(lan: &Lan, ev: &Event) {
    match ev {
        Event::SearchDone { search, results } => {
            let found = super::super::lock_sdk(&H, "eos.sessions.h")
                .search
                .finds
                .remove(search);
            let Some((handle, cb, cd, specific)) = found else {
                return;
            };
            {
                let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
                let h = &mut *h;
                for l in results {
                    crate::eos::shared_handles::fifo_insert_set(
                        &mut h.ids,
                        &mut h.ids_order,
                        l.id.clone(),
                        super::MAX_SESSION_IDS,
                    );
                }
                if let Some(s) = h.search.searches.get_mut(&handle) {
                    s.results = results.clone();
                    s.searching = false;
                }
            }
            trace("EOS_SessionSearch_Find(done)", || {
                format!("{} results", results.len())
            });
            let r = if specific && results.is_empty() {
                NOT_FOUND
            } else {
                SUCCESS
            };
            let info = abi::Completion {
                ResultCode: r,
                ClientData: cd,
            };
            // SAFETY: `cb` is the game-supplied EOS completion callback for `search_find`.
            unsafe { call(cb, &info) };
        }
        Event::JoinDone { lobby, result } => {
            let (token, count, code, evicted_waiting) = {
                let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
                let Some(waiting) = h.joins.remove(lobby) else {
                    return;
                };
                h.joins_order.retain(|k| k != lobby);
                let count = waiting.len();
                let code = match result {
                    JoinResult::Ok => {
                        for w in &waiting {
                            h.sessions.insert(
                                w.name.clone(),
                                Session {
                                    id: lobby.clone(),
                                    presence: w.presence,
                                },
                            );
                        }
                        SUCCESS
                    }
                    JoinResult::Full => SESSION_TOO_MANY_PLAYERS,
                    JoinResult::NotAllowed | JoinResult::WrongSecret => SESSION_NOT_ALLOWED,
                    JoinResult::NotFound | JoinResult::TimedOut => SESSION_INVALID,
                };
                const MAX_DELIVERING: usize = 128;
                let evicted_waiting = if h.delivering.len() >= MAX_DELIVERING
                    && let Some(&oldest) = h.delivering.keys().min()
                {
                    h.delivering.remove(&oldest).map(|(_, w)| w)
                } else {
                    None
                };
                let token = h.next_delivery;
                h.next_delivery = h.next_delivery.wrapping_add(1);
                h.delivering.insert(token, (lobby.clone(), waiting));
                (token, count, code, evicted_waiting)
            };
            if let Some(evicted) = evicted_waiting {
                for w in evicted {
                    let info = abi::Completion {
                        ResultCode: LIMIT_EXCEEDED,
                        ClientData: w.cd,
                    };
                    // SAFETY: `w.cb` is the game-supplied EOS completion callback for `join_session`.
                    unsafe { call(w.cb, &info) };
                }
            }
            trace("EOS_Sessions_JoinSession(done)", || {
                format!("{lobby} {result:?} ({count} call(s))")
            });
            // As with lobbies: a LAN join beats any game's "joining" screen otherwise.
            if !later_after(super::super::lobby::JOIN_LATENCY, move || {
                deliver_join_token(token, code);
            }) {
                // Delayed queue is full: deliver immediately outside the lock rather than
                // leaving the game hung while `h.sessions` already reflects the join.
                deliver_join_token(token, code);
            }
        }
        Event::LobbyUpdated { lobby } if !lan.is_owner(lobby) => {
            super::super::lock_sdk(&H, "eos.sessions.h")
                .registered
                .remove(lobby);
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
            ..
        } if should_drop_session(lan.me(), *member, *status) => {
            // The host ended the session or removed us from it: drop local session state
            // and cancel any in-flight join completions.
            for w in drop_local_session(lobby) {
                done(w.cb, w.cd, SESSION_INVALID);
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

pub(super) fn should_drop_session(
    me: peerparty_core::PeerId,
    member: peerparty_core::PeerId,
    status: peerparty_core::MemberStatus,
) -> bool {
    matches!(status, peerparty_core::MemberStatus::Closed)
        || (member == me
            && matches!(
                status,
                peerparty_core::MemberStatus::Kicked
                    | peerparty_core::MemberStatus::Left
                    | peerparty_core::MemberStatus::Disconnected
            ))
}

fn deliver_join_token(token: u64, code: i32) {
    let waiting = {
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        let Some((_lobby_id, waiting)) = h.delivering.remove(&token) else {
            return;
        };
        waiting
    };
    for w in waiting {
        let info = abi::Completion {
            ResultCode: code,
            ClientData: w.cd,
        };
        // SAFETY: `w.cb` is the game-supplied EOS completion callback for `join_session`.
        unsafe { call(w.cb, &info) };
    }
}

pub(super) fn drop_local_session(lobby: &str) -> Vec<PendingJoin> {
    let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
    h.sessions.retain(|_, s| s.id != lobby);
    h.registered.remove(lobby);
    let mut out = h.joins.remove(lobby).unwrap_or_default();
    h.joins_order.retain(|k| k != lobby);
    h.delivering.retain(|_, (id, waiters)| {
        if id == lobby {
            out.append(waiters);
            false
        } else {
            true
        }
    });
    out
}

#[cfg(test)]
mod deliver_tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
    static LAST_CODE: AtomicI32 = AtomicI32::new(-1);
    static LAST_CD: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn test_cb(info: *const abi::Completion) {
        // SAFETY: `deliver_join_token` passes a valid stack reference to `abi::Completion`.
        let info = unsafe { &*info };
        CALL_COUNT.fetch_add(1, Ordering::SeqCst);
        LAST_CODE.store(info.ResultCode, Ordering::SeqCst);
        LAST_CD.store(info.ClientData, Ordering::SeqCst);
    }

    #[test]
    fn deliver_join_token_invokes_callbacks_once_outside_lock() {
        CALL_COUNT.store(0, Ordering::SeqCst);
        LAST_CODE.store(-1, Ordering::SeqCst);
        LAST_CD.store(0, Ordering::SeqCst);

        let token = 0x51A0_0001;
        {
            let mut h = super::super::super::lock_sdk(&H, "eos.sessions.h");
            h.delivering.insert(
                token,
                (
                    "test-lobby-deliver".into(),
                    vec![PendingJoin {
                        name: "slot".into(),
                        presence: false,
                        cb: test_cb as *const () as usize,
                        cd: 0xBEEF,
                    }],
                ),
            );
        }

        // First call removes the token and invokes the callback with the given result code.
        deliver_join_token(token, SUCCESS);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_CODE.load(Ordering::SeqCst), SUCCESS);
        assert_eq!(LAST_CD.load(Ordering::SeqCst), 0xBEEF);
        assert!(
            !super::super::super::lock_sdk(&H, "eos.sessions.h")
                .delivering
                .contains_key(&token)
        );

        // Second call is a no-op because the token was already removed.
        deliver_join_token(token, SESSION_INVALID);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_CODE.load(Ordering::SeqCst), SUCCESS);
    }
}
