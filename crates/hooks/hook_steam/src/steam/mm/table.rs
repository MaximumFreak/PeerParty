//! `ISteamMatchmaking` vtable method implementations, split into two sub-tables to stay
//! under the per-function size limit.

use std::ffi::c_char;

use peerparty_core::{Attr, Lobby, Query, Value};

use super::{
    CHAT_MAX, ENTER_DOESNT_EXIST, ENTER_SUCCESS, Filter, KEY_JOINABLE, KEY_SERVER, KEY_TYPE,
    LOBBY_CREATED, LOBBY_ENTER, LOBBY_GAME_CREATED, LobbyCreatedT, LobbyEnterT, LobbyGameCreatedT,
    NS, STATE, TYPE_INVISIBLE, add_chat, chat_socket, copy_out, core_id, data_update, edit,
    enter_result, forget_lobby, is_hidden, lan, leave_other_regular, lobby_for, new_lobby_id,
    note_latest, parse_server, permission, resolve_server_ip_for_lobby, s, server_text, set_hidden,
    text, view, visible, visible_text,
};
use crate::log;
use crate::steam::lan::{bytes, c_str, peer_of, publish_presence, steam_id};
use crate::steam::obj::vtable_group;

vtable_group! {
    fn matchmaking_list_and_data() {
        "RequestLobbyList" fn request_lobby_list(_this: usize) -> u64 {
            let call = crate::steam::new_call();
            let Some(lan) = lan() else { return 0 };
            let mut q = Query::new(NS);
            q.max_results = 500;
            let search = lan.search(q);
            let prev_call = {
                let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
                let wanted = std::mem::take(&mut st.next);
                st.search.replace((search, call, wanted)).map(|(_, old_call, _)| old_call)
            };
            if let Some(old_call) = prev_call {
                let r = bytes(&super::LobbyMatchListT { count: 0 });
                crate::steam::complete(old_call, super::LOBBY_MATCH_LIST, r);
            }
            log!("steam-lan RequestLobbyList call={call:#x}");
            call
        }
        "AddRequestLobbyListStringFilter" fn add_string_filter(_this: usize, key: *const c_char, value: *const c_char, cmp: i32) {
            const MAX_LOBBY_FILTERS: usize = 64;
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            if st.next.filters.len() < MAX_LOBBY_FILTERS {
                st.next.filters.push(Filter::Str(s(key), s(value), cmp));
            }
        }
        "AddRequestLobbyListNumericalFilter" fn add_numerical_filter(_this: usize, key: *const c_char, value: i32, cmp: i32) {
            const MAX_LOBBY_FILTERS: usize = 64;
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            if st.next.filters.len() < MAX_LOBBY_FILTERS {
                st.next.filters.push(Filter::Num(s(key), value as i64, cmp));
            }
        }
        "AddRequestLobbyListNearValueFilter" fn add_near_filter(_this: usize, key: *const c_char, value: i32) {
            const MAX_LOBBY_FILTERS: usize = 64;
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            if st.next.near.len() < MAX_LOBBY_FILTERS {
                st.next.near.push((s(key), value as i64));
            }
        }
        "AddRequestLobbyListFilterSlotsAvailable" fn add_slots_filter(_this: usize, n: i32) {
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").next.slots = Some(n.max(0) as u32);
        }
        "AddRequestLobbyListResultCountFilter" fn add_count_filter(_this: usize, n: i32) {
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").next.max_results = Some(n.max(0) as usize);
        }
        "AddRequestLobbyListDistanceFilter" fn ignore_i32(_this: usize, _v: i32) {}
        "AddRequestLobbyListCompatibleMembersFilter" fn ignore_u64(_this: usize, _v: u64) {}
        "GetLobbyByIndex" pub(super) fn get_lobby_by_index(_this: usize, ret: *mut u64, index: i32) -> *mut u64 {
            let id = usize::try_from(index)
                .ok()
                .and_then(|i| crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").results.get(i).copied())
                .unwrap_or(0);
            if !ret.is_null() {
                // SAFETY: caller checked `ret` is non-null and Steamworks provides a writable CSteamID out-slot.
                unsafe { ret.write_unaligned(id) };
            }
            ret
        }
        "CreateLobby" fn create_lobby(_this: usize, kind: i32, max_members: i32) -> u64 {
            let call = crate::steam::new_call();
            let Some(lan) = lan() else { return 0 };
            let id = new_lobby_id();
            let mut l = Lobby::new(NS);
            l.id = core_id(id);
            l.max_members = max_members.clamp(1, 250) as u32;
            l.permission = permission(kind as i64, true);
            l.join_by_id = true;
            set_hidden(&mut l, KEY_TYPE, kind.to_string());
            let created = lan.create_lobby(l).is_ok();
            log!("steam-lan CreateLobby type={kind} max={max_members} -> {id} ({created})");
            if created {
                crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").note_lobby_entered(id, [lan.me()]);
                note_latest(id);
                if i64::from(kind) != TYPE_INVISIBLE {
                    leave_other_regular(id);
                }
            }
            let result = LobbyCreatedT {
                result: if created { 1 } else { 2 },
                lobby: if created { id } else { 0 },
            };
            crate::steam::complete(call, LOBBY_CREATED, bytes(&result));
            crate::steam::inject(LOBBY_CREATED, bytes(&result));
            if created {
                crate::steam::inject(
                    LOBBY_ENTER,
                    bytes(&LobbyEnterT {
                        lobby: id,
                        permissions: 0,
                        locked: kind == 0,
                        response: ENTER_SUCCESS,
                    }),
                );
                data_update(id, id, true);
                publish_presence();
            }
            call
        }
        "JoinLobby" fn join_lobby(_this: usize, lobby: u64) -> u64 {
            crate::steam::gs::note_join_activity();
            let call = crate::steam::new_call();
            let Some(lan) = lan() else { return 0 };
            let core = core_id(lobby);
            if lan.lobby(&core).is_some() {
                note_latest(lobby);
                enter_result(lobby, call, ENTER_SUCCESS);
                return call;
            }
            let known = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").known.get(&lobby).cloned();
            let r = match &known {
                Some(l) => lan.join(l).or_else(|_| lan.join_by_id(NS, &core)),
                None => lan.join_by_id(NS, &core),
            };
            log!("steam-lan JoinLobby {lobby} -> {r:?}");
            match r {
                Ok(()) => {
                    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
                    let st = &mut *st;
                    crate::util::baas::bounded_fifo_insert(
                        &mut st.joins,
                        &mut st.joins_order,
                        core,
                        call,
                        super::MAX_TRACKED_LOBBIES,
                        false,
                    );
                }
                Err(_) => enter_result(lobby, call, ENTER_DOESNT_EXIST),
            }
            call
        }
        "LeaveLobby" fn leave_lobby(_this: usize, lobby: u64) {
            if let Some(lan) = lan() {
                let r = lan.leave(&core_id(lobby));
                log!("steam-lan LeaveLobby {lobby} -> {r:?}");
            }
            forget_lobby(lobby);
            publish_presence();
        }
        "InviteUserToLobby" fn invite_user_to_lobby(_this: usize, lobby: u64, user: u64) -> bool {
            match (lobby_for(lobby), peer_of(user)) {
                (Some(l), Some(p)) => crate::invite::send_lobby(Some(p), l) > 0,
                _ => false,
            }
        }
        "GetNumLobbyMembers" fn get_num_lobby_members(_this: usize, lobby: u64) -> i32 {
            view(lobby).map_or(0, |l| l.members.len() as i32)
        }
        "GetLobbyMemberByIndex" pub(super) fn get_lobby_member_by_index(_this: usize, ret: *mut u64, lobby: u64, index: i32) -> *mut u64 {
            let id = usize::try_from(index)
                .ok()
                .and_then(|i| view(lobby).and_then(|l| l.members.get(i).map(|m| steam_id(m.id))))
                .unwrap_or(0);
            crate::steam::lan::dump_answer(&format!("member #{index}"), || id.to_string());
            crate::log::throttled_key(("steam-lan member", &lobby, &index, &id), 1, |_| log!("steam-lan GetLobbyMemberByIndex {lobby} #{index} -> {id}"));
            if !ret.is_null() {
                // SAFETY: caller checked `ret` is non-null and Steamworks provides a writable CSteamID out-slot.
                unsafe { ret.write_unaligned(id) };
            }
            ret
        }
        "GetLobbyData" fn get_lobby_data(_this: usize, lobby: u64, key: *const c_char) -> *const c_char {
            let k = s(key);
            let v = view(lobby)
                .and_then(|l| {
                    let v = visible_text(&l, &k)?;
                    let mapped = crate::steam::lan::ids_in_text(l.owner, v.clone());
                    if mapped != v {
                        crate::log::throttled_key(("steam-lan lobby data mapped", &k), 3, |n| {
                            log!("steam-lan GetLobbyData {k}: {v} is {mapped} here (SteamIDs as this copy knows them) n={n}");
                        });
                    }
                    Some(mapped)
                })
                .unwrap_or_default();
            c_str(&v)
        }
        "SetLobbyData" fn set_lobby_data(_this: usize, lobby: u64, key: *const c_char, value: *const c_char) -> bool {
            let (k, v) = (s(key), s(value));
            if crate::steam::lan::dump_max() > 0 {
                crate::steam::lan::dump("set-lobby-data", None, format!("{k}={v}").as_bytes());
            }
            crate::log::throttled_key(("steam-lan set lobby data", &k), 3, |n| {
                log!("steam-lan SetLobbyData {k}={} n={n}", v.chars().take(120).collect::<String>());
            });
            if k.is_empty() || is_hidden(&k) {
                return false;
            }
            edit(lobby, |l| {
                peerparty_core::set_attr(&mut l.attrs, Attr { key: k, value: Value::Str(v), public: true });
            })
        }
        "GetLobbyDataCount" fn get_lobby_data_count(_this: usize, lobby: u64) -> i32 {
            view(lobby).map_or(0, |l| visible(&l.attrs).count() as i32)
        }
        "GetLobbyDataByIndex" pub(super) fn get_lobby_data_by_index(
            _this: usize,
            lobby: u64,
            index: i32,
            key: *mut c_char,
            key_size: i32,
            value: *mut c_char,
            value_size: i32,
        ) -> bool {
            let Some(l) = view(lobby) else { return false };
            let Some(a) = usize::try_from(index).ok().and_then(|i| visible(&l.attrs).nth(i)) else {
                return false;
            };
            copy_out(key, key_size, &a.key);
            copy_out(value, value_size, &crate::steam::lan::ids_in_text(l.owner, a.value.text()));
            true
        }
        "DeleteLobbyData" fn delete_lobby_data(_this: usize, lobby: u64, key: *const c_char) -> bool {
            let k = s(key);
            if is_hidden(&k) {
                return false;
            }
            edit(lobby, |l| {
                peerparty_core::remove_attr(&mut l.attrs, &k);
            })
        }
    }
}

vtable_group! {
    fn matchmaking_lobby_ops() {
        "GetLobbyMemberData" fn get_lobby_member_data(_this: usize, lobby: u64, user: u64, key: *const c_char) -> *const c_char {
            let k = s(key);
            let v = (|| {
                let l = view(lobby)?;
                let p = peer_of(user)?;
                let a = l.member(p)?.attrs.iter().find(|a| a.key.eq_ignore_ascii_case(&k))?;
                Some(crate::steam::lan::ids_in_text(p, a.value.text()))
            })()
            .unwrap_or_default();
            c_str(&v)
        }
        "SetLobbyMemberData" fn set_lobby_member_data(_this: usize, lobby: u64, key: *const c_char, value: *const c_char) {
            let (k, v) = (s(key), s(value));
            if crate::steam::lan::dump_max() > 0 {
                crate::steam::lan::dump("set-member-data", None, format!("{k}={v}").as_bytes());
            }
            if k.is_empty() || is_hidden(&k) {
                return;
            }
            let Some(lan) = lan() else { return };
            // The same value again changes nothing, and Steam says nothing about it: a game
            // that sets its member data on every LobbyDataUpdate_t would otherwise answer
            // its own update forever.
            let same = lan
                .lobby(&core_id(lobby))
                .and_then(|l| l.member(lan.me()).and_then(|m| m.attrs.iter().find(|a| a.key.eq_ignore_ascii_case(&k)).map(|a| a.value.text() == v)))
                .unwrap_or(false);
            crate::log_throttled!(4, |n| {
                log!("steam-lan SetLobbyMemberData n={n} {k}{}", if same { " (unchanged: no update)" } else { "" });
            });
            if same {
                return;
            }
            let a = Attr { key: k, value: Value::Str(v), public: false };
            if lan.update(&core_id(lobby), None, &[a], &[]).is_ok() {
                data_update(lobby, crate::steam::lan::my_steam_id(), true);
            }
        }
        "SendLobbyChatMsg" fn send_lobby_chat_msg(_this: usize, lobby: u64, body: *const u8, len: i32) -> bool {
            let (Some(lan), Some(l)) = (lan(), view(lobby)) else { return false };
            let Ok(n) = usize::try_from(len) else { return false };
            if n == 0 {
                return false;
            }
            // SAFETY: `bounded_bytes` validates non-null and bounds the slice to `CHAT_MAX`.
            let Some(data) = (unsafe { crate::sys::ffi::bounded_bytes(body, n, CHAT_MAX) }) else {
                return false;
            };
            let me = lan.me();
            let sock = chat_socket(lobby);
            for m in l.members.iter().filter(|m| m.id != me) {
                lan.send(
                    m.id,
                    &sock,
                    0,
                    &crate::steam::lan::ids_out(m.id, data),
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
            add_chat(lobby, crate::steam::lan::my_steam_id(), data.to_vec());
            true
        }
        "GetLobbyChatEntry" pub(super) fn get_lobby_chat_entry(
            _this: usize,
            lobby: u64,
            chat_id: i32,
            user: *mut u64,
            data: *mut u8,
            cap: i32,
            kind: *mut i32,
        ) -> i32 {
            let st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            let Some((from, k, body)) = (chat_id >= 0).then(|| st.chat.get(lobby, chat_id as u32)).flatten() else {
                return 0;
            };
            let n = body.len().min(cap.max(0) as usize);
            // SAFETY: each out-pointer is null-checked and `n` is clamped to `body.len()` and `cap`.
            unsafe {
                if !user.is_null() {
                    user.write_unaligned(*from);
                }
                if !kind.is_null() {
                    *kind = *k as i32;
                }
                if !data.is_null() {
                    std::ptr::copy_nonoverlapping(body.as_ptr(), data, n);
                }
            }
            n as i32
        }
        "RequestLobbyData" fn request_lobby_data(_this: usize, lobby: u64) -> bool {
            let Some(lan) = lan() else { return false };
            if lan.lobby(&core_id(lobby)).is_some() {
                // A lobby we're in is always up to date: answered, but at most once a second,
                // so a game that asks again on every LobbyDataUpdate_t isn't answered in a loop.
                let answer = {
                    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
                    let due = st.data_answered.get(&lobby).is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1));
                    if due {
                        let st = &mut *st;
                        crate::util::baas::bounded_fifo_insert(
                            &mut st.data_answered,
                            &mut st.data_answered_order,
                            lobby,
                            std::time::Instant::now(),
                            super::MAX_TRACKED_LOBBIES,
                            false,
                        );
                    }
                    due
                };
                crate::log_throttled!(4, |n| {
                    log!("steam-lan RequestLobbyData n={n} for a lobby we're in{}", if answer { "" } else { " (answered within the last second: not again)" });
                });
                if answer {
                    data_update(lobby, lobby, true);
                }
                return true;
            }
            let mut q = Query::new(NS);
            q.lobby_id = Some(core_id(lobby));
            q.max_results = 1;
            let search = lan.search(q);
            {
                let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
                let st = &mut *st;
                crate::util::baas::bounded_fifo_insert(
                    &mut st.data_requests,
                    &mut st.data_requests_order,
                    search,
                    lobby,
                    super::MAX_TRACKED_LOBBIES,
                    false,
                );
            }
            true
        }
        "SetLobbyGameServer" fn set_lobby_game_server(_this: usize, lobby: u64, ip: u32, port: u16, server: u64) {
            let v = server_text(ip, port, server);
            if edit(lobby, |l| set_hidden(l, KEY_SERVER, v.clone())) {
                {
                    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
                    let st = &mut *st;
                    crate::util::baas::bounded_fifo_insert(
                        &mut st.servers,
                        &mut st.servers_order,
                        lobby,
                        v,
                        super::MAX_TRACKED_LOBBIES,
                        false,
                    );
                }
                crate::steam::inject(
                    LOBBY_GAME_CREATED,
                    bytes(&LobbyGameCreatedT { lobby, server, ip, port }),
                );
            }
        }
        "GetLobbyGameServer" fn get_lobby_game_server(_this: usize, lobby: u64, ip: *mut u32, port: *mut u16, server: *mut u64) -> bool {
            let Some(l) = view(lobby) else {
                return false;
            };
            let Some((raw_ip, b, c)) = text(&l, KEY_SERVER).and_then(|v| parse_server(&v)) else {
                return false;
            };
            let a = resolve_server_ip_for_lobby(&l, raw_ip, b);
            // SAFETY: each out-pointer is null-checked and Steamworks provides writable storage.
            unsafe {
                if !ip.is_null() {
                    *ip = a;
                }
                if !port.is_null() {
                    *port = b;
                }
                if !server.is_null() {
                    server.write_unaligned(c);
                }
            }
            true
        }
        "SetLobbyMemberLimit" fn set_lobby_member_limit(_this: usize, lobby: u64, max: i32) -> bool {
            edit(lobby, |l| l.max_members = max.clamp(1, 250) as u32)
        }
        "GetLobbyMemberLimit" fn get_lobby_member_limit(_this: usize, lobby: u64) -> i32 {
            view(lobby).map_or(0, |l| l.max_members as i32)
        }
        "SetLobbyType" fn set_lobby_type(_this: usize, lobby: u64, kind: i32) -> bool {
            edit(lobby, |l| set_hidden(l, KEY_TYPE, kind.to_string()))
        }
        "SetLobbyJoinable" fn set_lobby_joinable(_this: usize, lobby: u64, joinable: bool) -> bool {
            edit(lobby, |l| set_hidden(l, KEY_JOINABLE, (joinable as u8).to_string()))
        }
        "GetLobbyOwner" fn get_lobby_owner(_this: usize, ret: *mut u64, lobby: u64) -> *mut u64 {
            let id = view(lobby).map_or(0, |l| steam_id(l.owner));
            crate::steam::lan::dump_answer("owner", || id.to_string());
            crate::log::throttled_key(("steam-lan owner", &lobby, &id), 1, |_| log!("steam-lan GetLobbyOwner {lobby} -> {id}"));
            if !ret.is_null() {
                // SAFETY: caller checked `ret` is non-null and Steamworks provides a writable CSteamID out-slot.
                unsafe { ret.write_unaligned(id) };
            }
            ret
        }
        "SetLobbyOwner" fn set_lobby_owner(_this: usize, lobby: u64, owner: u64) -> bool {
            match (lan(), peer_of(owner)) {
                (Some(lan), Some(p)) => lan.promote(&core_id(lobby), p).is_ok(),
                _ => false,
            }
        }
        "SetLinkedLobby" fn set_linked_lobby(_this: usize, _lobby: u64, _dependent: u64) -> bool { false }
    }
}

pub fn matchmaking() -> Vec<(&'static str, usize)> {
    let mut methods = matchmaking_list_and_data();
    methods.extend(matchmaking_lobby_ops());
    methods
}
