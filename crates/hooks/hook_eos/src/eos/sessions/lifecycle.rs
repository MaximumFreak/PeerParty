//! EOS Sessions lifecycle, modification handle setters, and player registration.

use peerparty_core::{Lobby, LobbyError, Permission};

use super::state::{
    CreateOptions, H, JoinOptions, KEY_HOST, KEY_JIP, KEY_STATE, MAX_SESSION_IDS, ModObj, NS,
    PendingJoin, PlayersOptions, RegisterInfo, SESSION_ALREADY_EXISTS, SESSION_TOO_MANY_PLAYERS,
    STATE_ENDED, STATE_IN_PROGRESS, STATE_PENDING, Session, UpdateInfo, done, edit_hosted,
    is_hidden, lobby_error, name_of, preserve_live_session_attrs, ptr_text, registered, session_id,
    set_hidden, set_registered, state, with_mod,
};
use crate::eos::abi::{self, result::*};
use crate::eos::ids::{self, intern, text};
use crate::eos::shared_handles::{AttrCopy, eos_fn, handle_key};
use crate::eos::{call, lan, later, trace};

eos_fn! {
    pub(super) create_modification(_h: usize, o: *const CreateOptions, out: *mut usize) -> i32 => {
        if o.is_null() || out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; v1 fields are present in all versions of `CreateOptions`.
        let (api_version, name_ptr, bucket_ptr, max_players) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).SessionName).read(),
                std::ptr::addr_of!((*o).BucketId).read(),
                std::ptr::addr_of!((*o).MaxPlayers).read(),
            )
        };
        let Some(name) = name_of(name_ptr) else { return INVALID_PARAMETERS; };
        let mut l = Lobby::new(NS);
        // SAFETY: `text` handles null and expects a NUL-terminated C string when non-null.
        l.bucket = unsafe { text(bucket_ptr) }.unwrap_or_default();
        l.max_members = max_players.clamp(1, 256);
        l.join_by_id = true;
        l.host_migration = false;
        let presence = api_version >= 2
            // SAFETY: `api_version >= 2` guarantees `bPresenceEnabled` is in bounds.
            && unsafe { std::ptr::addr_of!((*o).bPresenceEnabled).read() } != 0;
        if api_version >= 3 {
            // SAFETY: `api_version >= 3` guarantees `SessionId` is in bounds.
            let sid_ptr = unsafe { std::ptr::addr_of!((*o).SessionId).read() };
            // SAFETY: `text` handles null and expects a NUL-terminated C string when non-null.
            l.id = unsafe { text(sid_ptr) }.unwrap_or_default();
        }
        let m = Box::new(ModObj {
            name,
            creating: true,
            edited: l,
            presence,
        });
        let k = handle_key(&*m);
        {
            let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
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
    pub(super) update_modification(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(name) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        let Some(l) = session_id(&name).and_then(|id| lan()?.lobby(&id)) else { return NOT_FOUND; };
        let m = Box::new(ModObj { name, creating: false, edited: l, presence: false });
        let k = handle_key(&*m);
        {
            let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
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
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(b) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        with_mod(h, |m| { m.edited.bucket = b; SUCCESS })
    };
    pub(super) mod_set_host(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(a) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        with_mod(h, |m| { set_hidden(&mut m.edited, KEY_HOST, a); SUCCESS })
    };
    pub(super) mod_set_permission(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let Some(p) = u8::try_from(unsafe { (*o).Value }).ok().and_then(Permission::from_u8) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { m.edited.permission = p; SUCCESS })
    };
    pub(super) mod_set_jip(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { set_hidden(&mut m.edited, KEY_JIP, (allow as u8).to_string()); SUCCESS })
    };
    pub(super) mod_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let n = unsafe { (*o).Value };
        with_mod(h, |m| { m.edited.max_members = n.max(1); SUCCESS })
    };
    pub(super) mod_set_invites(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { m.edited.allow_invites = allow; SUCCESS })
    };
    pub(super) mod_ignore(h: usize, _o: usize) -> i32 => with_mod(h, |_| SUCCESS);
    pub(super) mod_add_attribute(h: usize, o: *const abi::AddAttributeOptions) -> i32 => {
        // Sessions advertise with 1 and keep private with 0: the lobby's visibility the other way round.
        let Some(a) = (!o.is_null())
            // SAFETY: `o` is checked non-null above before reading `Visibility` and `Attribute`.
            .then(|| unsafe {
                let advertise = (*o).Visibility == 1;
                AttrCopy::read((*o).Attribute, if advertise { abi::VISIBILITY_PUBLIC } else { 1 })
            })
            .flatten()
            .filter(|a| !is_hidden(&a.key))
        else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { peerparty_core::set_attr(&mut m.edited.attrs, a); SUCCESS })
    };
    pub(super) mod_remove_attribute(h: usize, o: *const abi::KeyOptions) -> i32 => {
        // SAFETY: `o` is checked non-null before reading `Key` as an optional C string.
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten().filter(|k| !is_hidden(k)) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { peerparty_core::remove_attr(&mut m.edited.attrs, &k); SUCCESS })
    };
    pub(super) update_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        let m = (!o.is_null())
            .then(|| {
                let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
                // SAFETY: `o` is checked non-null above.
                h.mods.get(&unsafe { (*o).Value }).map(|m| (m.name.clone(), m.creating, m.edited.clone(), m.presence))
            })
            .flatten();
        let finish = move |result: i32, name: String, id: String| {
            later(move || {
                let info = UpdateInfo {
                    ResultCode: result,
                    ClientData: cd,
                    SessionName: intern(&name),
                    SessionId: intern(&id),
                };
                // SAFETY: `cb` is the game-supplied EOS completion callback for `update_session`.
                unsafe { call(cb, &info) };
            });
        };
        let (Some((name, creating, mut edited, presence)), Some(lan)) = (m, lan()) else {
            return finish(INVALID_PARAMETERS, String::new(), String::new());
        };
        if creating {
            if session_id(&name).is_some() {
                return finish(SESSION_ALREADY_EXISTS, name, String::new());
            }
            // The host is registered in its own session.
            set_registered(&mut edited, &[lan.me()]);
            set_hidden(&mut edited, KEY_STATE, STATE_PENDING.to_string());
            match lan.create_lobby(edited) {
                Ok(l) => {
                    trace("EOS_Sessions_UpdateSession", || {
                        format!("created {name} id={} bucket={} max={}", l.id, l.bucket, l.max_members)
                    });
                    {
                        let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
                        let h = &mut *h;
                        crate::eos::shared_handles::fifo_insert_set(
                            &mut h.ids,
                            &mut h.ids_order,
                            l.id.clone(),
                            MAX_SESSION_IDS,
                        );
                        h.sessions.insert(name.clone(), Session { id: l.id.clone(), presence });
                    }
                    finish(SUCCESS, name, l.id);
                }
                Err(e) => finish(lobby_error(e), name, String::new()),
            }
        } else {
            let id = edited.id.clone();
            if let Some(live) = lan.lobby(&id) {
                preserve_live_session_attrs(&mut edited, &live);
            }
            let r = lan.update(&id, Some(&edited), &[], &[]);
            trace("EOS_Sessions_UpdateSession", || format!("updated {name} -> {r:?}"));
            finish(r.map_or_else(lobby_error, |_| SUCCESS), name, id);
        }
    };
    pub(super) destroy_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(name) = (unsafe { ptr_text(o) }) else { return done(cb, cd, INVALID_PARAMETERS); };
        let (s, cancelled_cbs, cancelled_ids) = {
            let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            let h = &mut *h;
            let s = h.sessions.remove(&name);
            if let Some(s) = &s {
                h.registered.remove(&s.id);
                h.ids.remove(&s.id);
                h.ids_order.retain(|k| k != &s.id);
            }
            let mut cancelled_cbs = Vec::new();
            let mut cancelled_ids = Vec::new();
            let mut cancel_waiters = |id: &str, waiters: &mut Vec<PendingJoin>| {
                let before = waiters.len();
                let mut kept = Vec::with_capacity(before);
                for entry in std::mem::take(waiters) {
                    if entry.name == name {
                        cancelled_cbs.push((entry.cb, entry.cd));
                    } else {
                        kept.push(entry);
                    }
                }
                *waiters = kept;
                if waiters.is_empty() {
                    if before > 0 {
                        cancelled_ids.push(id.to_owned());
                    }
                    false
                } else {
                    true
                }
            };
            h.joins.retain(|id, waiters| cancel_waiters(id, waiters));
            h.joins_order.retain(|k| h.joins.contains_key(k));
            h.delivering
                .retain(|_, (id, waiters)| cancel_waiters(id, waiters));
            (s, cancelled_cbs, cancelled_ids)
        };
        let had_pending = !cancelled_cbs.is_empty();
        for (wcb, wcd) in cancelled_cbs {
            done(wcb, wcd, NOT_FOUND);
        }
        if let Some(l) = lan() {
            for id in &cancelled_ids {
                let _ = l.leave(id);
            }
        }
        let Some(s) = s else {
            return done(cb, cd, if had_pending { SUCCESS } else { NOT_FOUND });
        };
        let r = lan().map_or(Err(LobbyError::NotFound), |l| l.leave(&s.id));
        trace("EOS_Sessions_DestroySession", || format!("{name} {} -> {r:?}", s.id));
        done(cb, cd, match r {
            Ok(()) | Err(LobbyError::NotFound) => SUCCESS,
            Err(e) => lobby_error(e),
        });
    };
    pub(super) join_session(_h: usize, o: *const JoinOptions, cd: usize, cb: usize) => {
        if o.is_null() { return done(cb, cd, INVALID_PARAMETERS); }
        // SAFETY: `o` is checked non-null above; v1 fields exist in all versions of `JoinOptions`.
        let (api_version, name_ptr, session_handle) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).SessionName).read(),
                std::ptr::addr_of!((*o).SessionHandle).read(),
            )
        };
        let name = name_of(name_ptr).unwrap_or_default();
        let target = crate::eos::lock_sdk(&H, "eos.sessions.h").details.get(&session_handle).map(|l| (**l).clone());
        let (Some(lan), Some(target), false) = (lan(), target, name.is_empty()) else {
            return done(cb, cd, INVALID_PARAMETERS);
        };
        if session_id(&name).is_some() { return done(cb, cd, SESSION_ALREADY_EXISTS); }
        let presence = api_version >= 2
            // SAFETY: `api_version >= 2` guarantees `bPresenceEnabled` is in bounds.
            && unsafe { std::ptr::addr_of!((*o).bPresenceEnabled).read() } != 0;
        trace("EOS_Sessions_JoinSession", || format!("{name} -> {} owner={}", target.id, target.owner));
        let err = {
            const MAX_SESSION_IDS: usize = 512;
            const MAX_SESSION_JOINS: usize = 128;
            {
                let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
                let h = &mut *h;
                crate::eos::shared_handles::fifo_insert_set(
                    &mut h.ids,
                    &mut h.ids_order,
                    target.id.clone(),
                    MAX_SESSION_IDS,
                );
                if let Some(waiting) = h.joins.get_mut(&target.id) {
                    waiting.push(PendingJoin {
                        name,
                        presence,
                        cb,
                        cd,
                    });
                    return;
                }
                if let Some((_, waiting)) = h.delivering.values_mut().find(|(id, _)| *id == target.id) {
                    waiting.push(PendingJoin {
                        name,
                        presence,
                        cb,
                        cd,
                    });
                    return;
                }
            }
            match lan.join(&target) {
                Ok(()) => {
                    let evicted_waiters = {
                        let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
                        let h = &mut *h;
                        let evicted = if h.joins.len() >= MAX_SESSION_JOINS
                            && !h.joins.contains_key(&target.id)
                        {
                            let mut removed = Vec::new();
                            while let Some(oldest) = h.joins_order.pop_front() {
                                if let Some(waiters) = h.joins.remove(&oldest) {
                                    removed = waiters;
                                    break;
                                }
                            }
                            removed
                        } else {
                            Vec::new()
                        };
                        let pending = PendingJoin {
                            name,
                            presence,
                            cb,
                            cd,
                        };
                        if let Some(slot) = h.joins.get_mut(&target.id) {
                            slot.push(pending);
                        } else {
                            h.joins.insert(target.id.clone(), vec![pending]);
                            h.joins_order.push_back(target.id);
                        }
                        evicted
                    };
                    for w in evicted_waiters {
                        done(w.cb, w.cd, LIMIT_EXCEEDED);
                    }
                    return;
                }
                Err(e) => e,
            }
        };
        done(cb, cd, lobby_error(err));
    };
    pub(super) start_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        set_state(o, cd, cb, STATE_IN_PROGRESS, &[STATE_PENDING, STATE_ENDED]);
    };
    pub(super) end_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        set_state(o, cd, cb, STATE_ENDED, &[STATE_IN_PROGRESS]);
    };
    pub(super) register_players(_h: usize, o: *const PlayersOptions, cd: usize, cb: usize) => {
        change_registration(o, cd, cb, true);
    };
    pub(super) unregister_players(_h: usize, o: *const PlayersOptions, cd: usize, cb: usize) => {
        // The unregister callback is the register one without the sanctioned list.
        change_registration(o, cd, cb, false);
    };
}

fn set_state(o: *const abi::PtrOptions, cd: usize, cb: usize, new: i32, allowed: &[i32]) {
    // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
    let Some(name) = (unsafe { ptr_text(o) }) else {
        return done(cb, cd, INVALID_PARAMETERS);
    };
    let Some(id) = session_id(&name) else {
        return done(cb, cd, NOT_FOUND);
    };
    let Some(lan) = lan() else {
        return done(cb, cd, NO_CONNECTION);
    };
    // Members follow the host's state; only the host moves it.
    if !lan.is_owner(&id) {
        return done(cb, cd, SUCCESS);
    }
    let now = lan.lobby(&id).map_or(STATE_PENDING, |l| state(&l));
    if !allowed.contains(&now) {
        return done(cb, cd, INVALID_PARAMETERS);
    }
    let r = edit_hosted(&name, |l| set_hidden(l, KEY_STATE, new.to_string()));
    done(cb, cd, r.err().unwrap_or(SUCCESS));
}

pub(super) fn players(o: &PlayersOptions) -> Result<Vec<peerparty_core::PeerId>, i32> {
    // SAFETY: `read_unaligned_vec` bounds-checks count and handles null `o.Players`.
    let raw = unsafe { crate::sys::ffi::read_unaligned_vec(o.Players, o.Count as usize, 1024) }
        .ok_or(INVALID_PARAMETERS)?;
    Ok(raw.into_iter().filter_map(ids::peer_of_puid).collect())
}

/// Players a register call changed, echoed back in its callback.
pub(super) fn players_done(
    cb: usize,
    cd: usize,
    result: i32,
    changed: Vec<peerparty_core::PeerId>,
) {
    later(move || {
        let ids: Vec<usize> = changed.iter().map(|p| ids::puid(*p)).collect();
        let info = RegisterInfo {
            ResultCode: result,
            ClientData: cd,
            Players: if ids.is_empty() {
                std::ptr::null()
            } else {
                ids.as_ptr()
            },
            Count: ids.len() as u32,
            Sanctioned: std::ptr::null(),
            SanctionedCount: 0,
        };
        // SAFETY: `cb` is the game-supplied EOS completion callback accepting `*const RegisterInfo`.
        unsafe { call(cb, &info) };
    });
}

fn change_registration(o: *const PlayersOptions, cd: usize, cb: usize, add: bool) {
    if o.is_null() {
        return players_done(cb, cd, INVALID_PARAMETERS, Vec::new());
    }
    // SAFETY: `o` is checked non-null above.
    let o = unsafe { &*o };
    let (Some(name), Some(lan)) = (name_of(o.SessionName), lan()) else {
        return players_done(cb, cd, INVALID_PARAMETERS, Vec::new());
    };
    let Some(id) = session_id(&name) else {
        return players_done(cb, cd, NOT_FOUND, Vec::new());
    };
    let Some(l) = lan.lobby(&id) else {
        return players_done(cb, cd, NOT_FOUND, Vec::new());
    };
    let hosting = lan.is_owner(&id);
    let mut list = if hosting {
        registered(&l)
    } else {
        crate::eos::lock_sdk(&H, "eos.sessions.h")
            .registered
            .get(&id)
            .cloned()
            .unwrap_or_else(|| registered(&l))
    };
    // Epic answers Success and echoes every player asked about, also those already
    // (un)registered: the host is registered here at creation, and Unreal's EOS
    // subsystem drops the session when registering itself answers anything else.
    let asked = match players(o) {
        Ok(list) => list,
        Err(code) => return players_done(cb, cd, code, Vec::new()),
    };
    let mut changed = Vec::new();
    for p in asked {
        let there = list.contains(&p);
        if add && !there {
            if list.len() as u32 >= l.max_members {
                return players_done(cb, cd, SESSION_TOO_MANY_PLAYERS, Vec::new());
            }
            list.push(p);
        } else if !add && there {
            list.retain(|x| *x != p);
        }
        changed.push(p);
    }
    let count = list.len();
    if hosting {
        let _ = edit_hosted(&name, |l| set_registered(l, &list));
    } else {
        const MAX_REGISTERED: usize = 256;
        let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
        if h.registered.len() >= MAX_REGISTERED
            && !h.registered.contains_key(&id)
            && let Some(oldest) = h.registered.keys().min().cloned()
        {
            h.registered.remove(&oldest);
        }
        h.registered.insert(id, list);
    }
    crate::log!(
        "eos-lan call EOS_Sessions_{}RegisterPlayers {name}: {} asked, {} registered",
        if add { "" } else { "Un" },
        changed.len(),
        count
    );
    players_done(cb, cd, SUCCESS, changed);
}
