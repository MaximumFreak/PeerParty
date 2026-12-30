//! EOS Lobby invites, modification, search, and details handle operations.

use std::ffi::c_char;

use peerparty_core::{Attr, Filter, Lobby, LobbyError, Permission, Value};

use super::super::abi::{self, result::*};
use super::super::ids::{self, text};
use super::super::shared_handles::{
    AttrCopy, eos_count_fn, eos_fn, hand_out_details_fifo, handle_key,
};
use super::super::{hand_out, lan, later, owned_str, trace};
use super::{H, ModObj, NS, call, complete, hand_out_attr, lobby_error};

// ---- invites ----

pub(super) fn hand_out_details(lobby: Lobby, out: *mut usize) -> i32 {
    let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
    let h = &mut *h;
    // SAFETY: `out` is checked non-null inside `hand_out_details_fifo` and caller passes valid out-pointer.
    unsafe {
        crate::eos::shared_handles::hand_out_details_fifo(
            &mut h.details,
            &mut h.details_order,
            lobby,
            out,
        )
    }
}

eos_fn! {
    pub(super) send_invite(_h: usize, o: *const abi::SendInviteOptions, cd: usize, cb: usize) => {
        let (id, target) = if o.is_null() {
            (String::new(), None)
        } else {
            // SAFETY: `o` is checked non-null; `LobbyId` is read as an optional NUL-terminated C string.
            unsafe { (text((*o).LobbyId).unwrap_or_default(), ids::peer_of_puid((*o).TargetUserId)) }
        };
        let lobby = lan().and_then(|l| l.lobby(&id));
        let r = match (lan(), lobby, target) {
            (Some(l), Some(lobby), Some(t)) => {
                let connect = crate::invite::connect_of(crate::net::Front::Eos);
                if l.invite(Some(t), &connect, Some(&lobby)) > 0 { SUCCESS } else { NOT_FOUND }
            }
            (_, None, _) => NOT_FOUND,
            _ => INVALID_USER,
        };
        trace("EOS_Lobby_SendInvite", || format!("{id} -> {target:?} {r}"));
        complete(cb, cd, r, &id);
    };
    pub(super) reject_invite(_h: usize, o: *const abi::RejectInviteOptions, cd: usize, cb: usize) => {
        // SAFETY: `o` is checked non-null before reading `InviteId` as an optional C string.
        let id = (!o.is_null()).then(|| unsafe { text((*o).InviteId) }).flatten().unwrap_or_default();
        let r = super::super::lock_sdk(&H, "eos.lobby.h").invites.reject(&id);
        complete(cb, cd, r, &id);
    };
    pub(super) invite_id_by_index(_h: usize, o: *const abi::IndexOptions, buf: *mut c_char, len: *mut i32) -> i32 => {
        // SAFETY: `copy_id_by_index` validates `o`, `buf`, and `len` per EOS ABI contract.
        unsafe { super::super::lock_sdk(&H, "eos.lobby.h").invites.copy_id_by_index(o, buf, len) }
    };
    pub(super) copy_by_invite(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; `Value` points to an optional C string.
        let id = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
        let h = &mut *h;
        match h.invites.by_invite_id(&id) {
            // SAFETY: `out` is a valid non-null out-pointer checked above.
            Some(l) => unsafe {
                hand_out_details_fifo(&mut h.details, &mut h.details_order, l, out)
            },
            None => NOT_FOUND,
        }
    };
    pub(super) copy_by_ui_event(_h: usize, o: *const abi::UiEventIdOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above.
        let ev = unsafe { (*o).UiEventId };
        let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
        let h = &mut *h;
        match h.invites.by_ui_event(ev) {
            // SAFETY: `out` is a valid non-null out-pointer checked above.
            Some(l) => unsafe {
                hand_out_details_fifo(&mut h.details, &mut h.details_order, l, out)
            },
            None => NOT_FOUND,
        }
    };
}

// ---- modification ----

fn with_mod(handle: usize, f: impl FnOnce(&mut ModObj) -> i32) -> i32 {
    match super::super::lock_sdk(&H, "eos.lobby.h")
        .mods
        .get_mut(&handle)
    {
        Some(m) => f(m),
        None => INVALID_PARAMETERS,
    }
}

eos_fn! {
    pub(super) update_lobby_modification(_h: usize, o: *const abi::LobbyIdOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; `LobbyId` is read as an optional C string.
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
        {
            let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
            let h = &mut *h;
            crate::eos::shared_handles::fifo_evict_if_full(
                &mut h.mods,
                &mut h.mods_order,
                &k,
                crate::eos::shared_handles::MAX_EOS_HANDLES,
            );
            if h.mods.insert(k, m).is_none() {
                h.mods_order.push_back(k);
            }
        }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = k };
        SUCCESS
    };
    pub(super) mod_set_bucket(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Value` as an optional C string.
        let Some(b) = (!o.is_null()).then(|| unsafe { text((*o).Value as *const c_char) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { m.edited.bucket = b; m.lobby_changed = true; SUCCESS })
    };
    pub(super) mod_set_permission(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let Some(p) = u8::try_from(unsafe { (*o).Value }).ok().and_then(Permission::from_u8) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { m.edited.permission = p; m.lobby_changed = true; SUCCESS })
    };
    pub(super) mod_set_max_members(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let n = unsafe { (*o).Value };
        with_mod(h, |m| { m.edited.max_members = n.max(1); m.lobby_changed = true; SUCCESS })
    };
    pub(super) mod_set_invites(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { m.edited.allow_invites = allow; m.lobby_changed = true; SUCCESS })
    };
    pub(super) mod_ignore(h: usize, _o: usize) -> i32 => with_mod(h, |_| SUCCESS);
    pub(super) mod_add_attribute(h: usize, o: *const abi::AddAttributeOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Attribute` and `Visibility`.
        let Some(a) = (!o.is_null()).then(|| unsafe { AttrCopy::read((*o).Attribute, (*o).Visibility) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        crate::log!("eos-lan lobby attribute {} = {:?} ({})", a.key, a.value, if a.public { "public" } else { "private" });
        if ours(&a) { return INVALID_PARAMETERS; }
        with_mod(h, |m| { peerparty_core::set_attr(&mut m.edited.attrs, a); m.lobby_changed = true; SUCCESS })
    };
    pub(super) mod_remove_attribute(h: usize, o: *const abi::KeyOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Key` as an optional C string.
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        if k.starts_with(char::from(1)) { return INVALID_PARAMETERS; }
        with_mod(h, |m| { peerparty_core::remove_attr(&mut m.edited.attrs, &k); m.lobby_changed = true; SUCCESS })
    };
    pub(super) mod_add_member_attribute(h: usize, o: *const abi::AddAttributeOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Attribute` and `Visibility`.
        let Some(a) = (!o.is_null()).then(|| unsafe { AttrCopy::read((*o).Attribute, (*o).Visibility) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| {
            m.member_remove.retain(|k| !k.eq_ignore_ascii_case(&a.key));
            peerparty_core::set_attr(&mut m.member_set, a);
            SUCCESS
        })
    };
    pub(super) mod_remove_member_attribute(h: usize, o: *const abi::KeyOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Key` as an optional C string.
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { peerparty_core::remove_attr(&mut m.member_set, &k); m.member_remove.push(k); SUCCESS })
    };
    pub(super) update_lobby(_h: usize, o: *const abi::UpdateLobbyOptions, cd: usize, cb: usize) => {
        let m = (!o.is_null())
            .then(|| {
                let h = super::super::lock_sdk(&H, "eos.lobby.h");
                // SAFETY: `o` is checked non-null above.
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

eos_fn! {
    pub(super) create_search(_h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        // SAFETY: `SearchStore::create` checks `o` and `out` for null before dereferencing.
        unsafe { super::super::lock_sdk(&H, "eos.lobby.h").search.create(NS, o, out) }
    };
    pub(super) search_set_lobby_id(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Value` as an optional C string.
        let id = (!o.is_null()).then(|| unsafe { text((*o).Value as *const c_char) }).flatten();
        super::super::lock_sdk(&H, "eos.lobby.h").search.set_id(h, id)
    };
    pub(super) search_set_target(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `SearchStore::set_target` checks `o` for null before dereferencing.
        unsafe { super::super::lock_sdk(&H, "eos.lobby.h").search.set_target(h, o) }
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
            _ => 0,
        };
        let filter = if a.key.eq_ignore_ascii_case("bucket") {
            Filter::Bucket { op, value: a.value.text() }
        } else if a.key.eq_ignore_ascii_case("mincurrentmembers") {
            Filter::MinMembers(as_int(&a.value))
        } else if a.key.eq_ignore_ascii_case("minslotsavailable") {
            Filter::MinSlots(as_int(&a.value))
        } else {
            Filter::Attr { key: a.key, op, value: a.value }
        };
        let filter_key = match &filter {
            Filter::Bucket { .. } => "bucket",
            Filter::MinMembers(_) => "mincurrentmembers",
            Filter::MinSlots(_) => "minslotsavailable",
            Filter::Attr { key, .. } => key.as_str(),
        }
        .to_string();
        super::super::lock_sdk(&H, "eos.lobby.h").search.set_filter(
            h,
            &filter_key,
            op,
            filter,
            "mincurrentmembers",
        )
    };
    pub(super) search_remove_parameter(h: usize, o: *const abi::RemoveParameterOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Key` as an optional C string.
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        // SAFETY: `o` was verified non-null above.
        let op = AttrCopy::op(unsafe { (*o).ComparisonOp });
        super::super::lock_sdk(&H, "eos.lobby.h")
            .search
            .remove_parameter(h, &k, op, "mincurrentmembers")
    };
    pub(super) search_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let n = unsafe { (*o).Value };
        if n == 0 || n > 200 { return INVALID_PARAMETERS; }
        super::super::lock_sdk(&H, "eos.lobby.h").search.with_mut(h, |s| { s.query.max_results = n; SUCCESS })
    };
    pub(super) search_find(h: usize, _o: usize, cd: usize, cb: usize) => {
        let Some(lan) = lan() else {
            return later(move || {
                // SAFETY: `cb` is the game-supplied EOS completion callback for `search_find`.
                unsafe { call(cb, &abi::Completion { ResultCode: NO_CONNECTION, ClientData: cd }) }
            });
        };
        let query_res = {
            let mut hs = super::super::lock_sdk(&H, "eos.lobby.h");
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
        let err = match query_res {
            Ok(q) => {
                trace("EOS_LobbySearch_Find", || format!("{q:?}"));
                let id = lan.search(q);
                let evicted = super::super::lock_sdk(&H, "eos.lobby.h")
                    .search
                    .record_find(id, (h, cb, cd, ()));
                if let Some((_, ecb, ecd, _)) = evicted {
                    later(move || {
                        // SAFETY: `ecb` is the game-supplied EOS completion callback for the evicted search.
                        unsafe {
                            call(
                                ecb,
                                &abi::Completion { ResultCode: LIMIT_EXCEEDED, ClientData: ecd },
                            );
                        }
                    });
                }
                None
            }
            Err(r) => Some(r),
        };
        if let Some(r) = err {
            later(move || {
                // SAFETY: `cb` is the game-supplied EOS completion callback for `search_find`.
                unsafe { call(cb, &abi::Completion { ResultCode: r, ClientData: cd }) }
            });
        }
    };
    pub(super) search_copy_result(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        let mut hs = super::super::lock_sdk(&H, "eos.lobby.h");
        let hs = &mut *hs;
        // SAFETY: `o` is checked non-null above.
        match unsafe { hs.search.get_result(h, o, INVALID_PARAMETERS) } {
            // SAFETY: `out` is checked non-null above.
            Ok(lobby) => unsafe {
                hand_out_details_fifo(&mut hs.details, &mut hs.details_order, lobby, out)
            },
            Err(code) => code,
        }
    };
    pub(super) copy_details_handle(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; `Value` points to an optional C string.
        let id = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        let Some(lobby) = lan().and_then(|l| l.lobby(&id)) else { return NOT_FOUND; };
        hand_out_details(lobby, out)
    };
}

// ---- details ----

fn with_details<R>(h: usize, missing: R, f: impl FnOnce(&Lobby) -> R) -> R {
    match super::super::lock_sdk(&H, "eos.lobby.h").details.get(&h) {
        Some(l) => f(l),
        None => missing,
    }
}

/// Lobby settings only CopyInfo reports, kept as attributes the game never sees (a key
/// starting with a control character no game sets): the presence flag, the voice room,
/// and whether a kicked member needs an invite to come back.
pub(super) const FLAG_PRESENCE: &str = "\u{1}eos:presence";
pub(super) const FLAG_RTC: &str = "\u{1}eos:rtc";
pub(super) const FLAG_REJOIN: &str = "\u{1}eos:rejoin";

/// Whether a lobby has a voice room (its creator asked for one).
pub(crate) fn has_rtc_room(l: &Lobby) -> bool {
    l.attr(FLAG_RTC).is_some()
}

fn ours(a: &Attr) -> bool {
    a.key.starts_with('\u{1}')
}

fn flag(l: &Lobby, key: &str) -> i32 {
    l.attr(key).is_some() as i32
}

eos_count_fn! {
    pub(super) invite_count(_h, _o) -> u32 => super::super::lock_sdk(&H, "eos.lobby.h").invites.count();
    pub(super) search_count(h, _o) -> u32 => super::super::lock_sdk(&H, "eos.lobby.h").search.count(h);
    pub(super) details_owner(h, _o) -> usize => with_details(h, 0, |l| ids::puid(l.owner));
    pub(super) details_attr_count(h, _o) -> u32 => with_details(h, 0, |l| l.attrs.iter().filter(|a| !ours(a)).count() as u32);
    pub(super) details_member_count(h, _o) -> u32 => with_details(h, 0, |l| l.members.len() as u32);
}

eos_fn! {
    pub(super) details_copy_info(h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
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
        let p = hand_out(info, keep);
        if p == 0 {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = p };
        SUCCESS
    };
    pub(super) details_attr_by_index(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above.
        let i = unsafe { (*o).Value } as usize;
        match with_details(h, None, |l| l.attrs.iter().filter(|a| !ours(a)).nth(i).cloned()) {
            Some(a) => {
                let p = hand_out_attr(&a);
                if p == 0 {
                    return LIMIT_EXCEEDED;
                }
                // SAFETY: `out` is checked non-null above.
                unsafe { *out = p };
                SUCCESS
            }
            None => INVALID_PARAMETERS,
        }
    };
    pub(super) details_attr_by_key(h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; `Value` points to an optional C string.
        let k = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        match with_details(h, None, |l| l.attr(&k).filter(|a| !ours(a)).cloned()) {
            Some(a) => {
                let p = hand_out_attr(&a);
                if p == 0 {
                    return LIMIT_EXCEEDED;
                }
                // SAFETY: `out` is checked non-null above.
                unsafe { *out = p };
                SUCCESS
            }
            None => {
                let have = with_details(h, String::new(), |l| {
                    l.attrs
                        .iter()
                        .filter(|a| !ours(a))
                        .map(|a| a.key.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                });
                crate::log!("eos-lan LobbyDetails attribute {k} not found (has: {have})");
                NOT_FOUND
            }
        }
    };
    pub(super) details_member_by_index(h: usize, o: *const abi::U32Options) -> usize => {
        if o.is_null() { return 0; }
        // SAFETY: `o` is checked non-null above.
        let i = unsafe { (*o).Value } as usize;
        with_details(h, 0, |l| l.members.get(i).map_or(0, |m| ids::puid(m.id)))
    };
    pub(super) details_member_attr_count(h: usize, o: *const abi::PtrOptions) -> u32 => {
        if o.is_null() { return 0; }
        // SAFETY: `o` is checked non-null above.
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).Value }) else {
            return 0;
        };
        with_details(h, 0, |l| l.member(peer).map_or(0, |m| m.attrs.len() as u32))
    };
    pub(super) details_member_attr_by_index(h: usize, o: *const abi::TargetAttrIndexOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above.
        let (target, i) = unsafe { ((*o).TargetUserId, (*o).AttrIndex as usize) };
        let attr = ids::peer_of_puid(target).and_then(|peer| {
            with_details(h, None, |l| l.member(peer).and_then(|m| m.attrs.get(i).cloned()))
        });
        match attr {
            Some(a) => {
                let p = hand_out_attr(&a);
                if p == 0 {
                    return LIMIT_EXCEEDED;
                }
                // SAFETY: `out` is checked non-null above.
                unsafe { *out = p };
                SUCCESS
            }
            None => INVALID_PARAMETERS,
        }
    };
    pub(super) details_member_attr_by_key(h: usize, o: *const abi::TargetAttrKeyOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; `AttrKey` is read as an optional C string.
        let (target, k) = unsafe { ((*o).TargetUserId, text((*o).AttrKey).unwrap_or_default()) };
        let attr = ids::peer_of_puid(target).and_then(|peer| {
            with_details(h, None, |l| {
                l.member(peer)
                    .and_then(|m| peerparty_core::find_attr(&m.attrs, &k).cloned())
            })
        });
        match attr {
            Some(a) => {
                let p = hand_out_attr(&a);
                if p == 0 {
                    return LIMIT_EXCEEDED;
                }
                // SAFETY: `out` is checked non-null above.
                unsafe { *out = p };
                SUCCESS
            }
            None => NOT_FOUND,
        }
    };
    pub(super) details_member_info(h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above.
        let target = unsafe { (*o).Value };
        let found = ids::peer_of_puid(target)
            .is_some_and(|peer| with_details(h, false, |l| l.member(peer).is_some()));
        if !found { return NOT_FOUND; }
        let info = abi::LobbyMemberInfo {
            ApiVersion: abi::LOBBYDETAILS_MEMBERINFO_API,
            UserId: target,
            // EOS_OPT_Unknown; every LAN peer is on this platform.
            Platform: 0,
            bAllowsCrossplay: 1,
        };
        let p = hand_out(info, Vec::new());
        if p == 0 {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = p };
        SUCCESS
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_core::{Member, PeerId};

    fn mk_attr(key: &str, val: &str) -> Attr {
        Attr {
            key: key.to_string(),
            value: Value::Str(val.to_string()),
            public: true,
        }
    }

    fn mk_lobby(member: PeerId) -> Lobby {
        Lobby {
            id: "r150-lobby".to_string(),
            namespace: NS.to_string(),
            owner: member,
            bucket: "b".to_string(),
            permission: Permission::Public,
            max_members: 4,
            allow_invites: true,
            host_migration: false,
            join_by_id: true,
            attrs: vec![
                mk_attr(FLAG_PRESENCE, "1"),
                mk_attr("MAP", "arena"),
                mk_attr(FLAG_RTC, "1"),
                mk_attr("MODE", "coop"),
            ],
            members: vec![Member {
                id: member,
                attrs: vec![mk_attr("ROLE", "host"), mk_attr("TEAM", "blue")],
            }],
            claim: Default::default(),
        }
    }

    #[test]
    fn details_attr_and_member_lookups_match_filtered_and_borrowed_semantics() {
        let member = PeerId([0x51; 16]);
        let missing = PeerId([0x52; 16]);
        let mut h = 0usize;
        assert_eq!(hand_out_details(mk_lobby(member), &mut h), SUCCESS);
        let puid_ok = ids::puid(member);
        let puid_miss = ids::puid(missing);

        // Filtered game attributes skip internal \u{1} keys.
        // SAFETY: `details_attr_count` ignores its options pointer.
        assert_eq!(unsafe { details_attr_count(h, 0) }, 2);

        let mut out = 0usize;
        let idx0 = abi::U32Options {
            ApiVersion: 1,
            Value: 0,
        };
        let idx1 = abi::U32Options {
            ApiVersion: 1,
            Value: 1,
        };
        let idx2 = abi::U32Options {
            ApiVersion: 1,
            Value: 2,
        };
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_attr_by_index(h, &idx0, &mut out) },
            SUCCESS
        );
        assert_ne!(out, 0);
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_attr_by_index(h, &idx1, &mut out) },
            SUCCESS
        );
        assert_ne!(out, 0);
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_attr_by_index(h, &idx2, &mut out) },
            INVALID_PARAMETERS
        );

        // Member presence & attribute count / index / key lookups.
        let ok_opt = abi::PtrOptions {
            ApiVersion: 1,
            Value: puid_ok,
        };
        let miss_opt = abi::PtrOptions {
            ApiVersion: 1,
            Value: puid_miss,
        };
        let bad_opt = abi::PtrOptions {
            ApiVersion: 1,
            Value: 0,
        };
        // SAFETY: Valid stack locals passed to EOS detail accessors.
        assert_eq!(unsafe { details_member_attr_count(h, &ok_opt) }, 2);
        // SAFETY: Valid stack locals passed to EOS detail accessors.
        assert_eq!(unsafe { details_member_attr_count(h, &miss_opt) }, 0);
        // SAFETY: Valid stack locals passed to EOS detail accessors.
        assert_eq!(unsafe { details_member_attr_count(h, &bad_opt) }, 0);

        let m_idx0 = abi::TargetAttrIndexOptions {
            ApiVersion: 1,
            TargetUserId: puid_ok,
            AttrIndex: 0,
        };
        let m_idx_oob = abi::TargetAttrIndexOptions {
            ApiVersion: 1,
            TargetUserId: puid_ok,
            AttrIndex: 5,
        };
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_member_attr_by_index(h, &m_idx0, &mut out) },
            SUCCESS
        );
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_member_attr_by_index(h, &m_idx_oob, &mut out) },
            INVALID_PARAMETERS
        );

        let m_key_hit = abi::TargetAttrKeyOptions {
            ApiVersion: 1,
            TargetUserId: puid_ok,
            AttrKey: c"TEAM".as_ptr(),
        };
        let m_key_miss = abi::TargetAttrKeyOptions {
            ApiVersion: 1,
            TargetUserId: puid_ok,
            AttrKey: c"NOPE".as_ptr(),
        };
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_member_attr_by_key(h, &m_key_hit, &mut out) },
            SUCCESS
        );
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_member_attr_by_key(h, &m_key_miss, &mut out) },
            NOT_FOUND
        );

        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_member_info(h, &ok_opt, &mut out) },
            SUCCESS
        );
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_member_info(h, &miss_opt, &mut out) },
            NOT_FOUND
        );
        assert_eq!(
            // SAFETY: Valid stack locals passed to EOS detail accessors.
            unsafe { details_member_info(h, &bad_opt, &mut out) },
            NOT_FOUND
        );
    }
}
