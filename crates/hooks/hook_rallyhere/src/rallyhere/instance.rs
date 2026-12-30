//! A session's player-hosted instance (`API §6.4`) and its connection strings.
//!
//! The leader's game hosts the match and tells the service where to reach it: the
//! instance is one JSON object kept in the session's lobby (`Session::instance`), so every
//! member's copy answers it. Only the leader writes it (`not_owner` for anyone else).
//!
//! A connection string a game gives is often an address on the host's own PC:
//! `127.0.0.1:7777`, `0.0.0.0:7777`, or its LAN address. A reader on another copy can't use
//! it as it is, so it is answered rewritten to where the host is from that copy: its LAN
//! address, or its stand-in address on internet play (`Lan::game_address`, the one the
//! other SDK layers hand out). Only the host's copy knows which addresses are its own, so
//! it decides when it writes: each connection string whose IPv4 `ip:port` has a loopback,
//! unspecified or local interface address is named in a private marker of the lobby's
//! instance attribute (`MARK`; `render` never shows it). A reader rewrites the marked
//! strings only, keeping a scheme before the IP and anything after the port; every other
//! string (an EOS P2P address, a third-party server) goes through unchanged, and the host
//! reads its own as it wrote them. The host is the instance's host player; when that player
//! is no longer in the session the strings go through unchanged. Strings are never logged:
//! an address that is logged goes through `peerparty_core::redact`.
//!
//! A public session's players take a RallyHere session's text up to `PUBLIC_VALUE_BYTES_LONG`
//! (this layer asks core for that on its own namespace; every other lobby stays at
//! `PUBLIC_VALUE_BYTES`): a longer instance would reach them as none at all.
//! So while this copy plays public sessions an instance that long is refused (`413`, and a
//! log line) rather than stored. It isn't split over several attributes: each value is
//! checked for addresses on its own on the way to a stranger (`redact::scrub`), and an
//! address cut in two would get through unreplaced.

use std::net::Ipv4Addr;

use peerparty_core::{Lan, Lobby, PUBLIC_VALUE_BYTES_LONG};

use super::config::InstanceDefaults;
#[cfg(test)]
pub(super) use super::instance_view::TEST_DEFAULTS;
pub use super::instance_view::visible;
use super::instance_view::{CONN, MARK, address_in, defaults};
use super::session::{
    K_INSTANCE, MAX_ATTR, MAX_TEXT, MAX_VALUE, Session, Why, apply, bound_instance, bounded_map,
    find, no_lan, not_found, not_owner, render_for, short, text_field, told,
};
use super::users::{player_id, player_uuid};
use super::{Reply, World, now_iso};
use crate::log;
use crate::util::encoding;
use crate::util::json::Json;

fn instance_not_found() -> Reply {
    Reply::err(
        404,
        "session_instance_not_found",
        "Session instance not found.",
        true,
    )
}

fn too_large() -> Reply {
    Reply::err(413, "payload_too_large", "The instance is too large.", true)
}

fn too_large_for_public() -> Reply {
    Reply::err(
        413,
        "payload_too_large",
        "The instance is too large for a public session.",
        true,
    )
}

#[cfg(test)]
thread_local! {
    /// Whether a test's copy counts as playing public sessions.
    pub(super) static TEST_PUBLIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether `lan`'s copy plays public sessions, whose players take only short lobby values.
fn plays_public(lan: &Lan) -> bool {
    #[cfg(test)]
    if TEST_PUBLIC.with(std::cell::Cell::get) {
        return true;
    }
    lan.public_status().is_some()
}

/// Whether the instance attribute `text` reaches a public session's players: no longer than
/// core's cap once our copy has written its stand-in over each address in it on the way out
/// (`redact::scrub`), each counted as long as a stand-in can be (198.18.0.0/15).
fn fits_public(text: &str) -> bool {
    let widest = Ipv4Addr::new(198, 19, 255, 255);
    peerparty_core::redact::scrub(K_INSTANCE, text, widest).map_or(text.len(), |s| s.len())
        <= PUBLIC_VALUE_BYTES_LONG
}

/// The session lobby when `lan`'s copy leads it.
fn led(lan: &Lan, id: &str) -> Result<Lobby, Reply> {
    let l = find(lan, id).ok_or_else(not_found)?;
    if l.owner != lan.me() {
        return Err(not_owner());
    }
    Ok(l)
}

/// Sets the lobby's instance to `instance` (or clears it), told to our player. An
/// instance too large for a lobby attribute is refused: every copy would read it as none;
/// so is one too large for a public session's players while we play public sessions.
fn store(lan: &Lan, l: &Lobby, instance: Option<Json>) -> Result<(), Reply> {
    if let Some(i) = &instance {
        let text = i.to_string();
        if text.len() > MAX_ATTR {
            return Err(too_large());
        }
        if plays_public(lan) && !fits_public(&text) {
            crate::log::throttled_key(("rallyhere instance too large", &l.id), 2, |n| {
                log!(
                    "rallyhere: instance of session {} refused (413): {} bytes, more than the {PUBLIC_VALUE_BYTES_LONG} a public session's players take n={n}",
                    l.id,
                    text.len()
                );
            });
            return Err(too_large_for_public());
        }
    }
    let mut s = Session::from_lobby(l);
    s.instance = instance;
    let mut edited = l.clone();
    edited.attrs = s.to_attrs();
    told(lan, &l.id, Why::Other, || apply(lan, &l.id, &edited))
}

use super::set_json_field as put;

/// The startup parameters a game sent, kept: `map` and `mode` as text, `misc_params` and
/// the keys the title's defaults name as a string or a map of text. Anything else is dropped.
fn startup_params(p: &Json, d: &InstanceDefaults) -> Json {
    let mut out: Vec<(String, Json)> = Vec::new();
    let extra = d
        .startup
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| !matches!(*k, "map" | "mode" | "misc_params"));
    for key in ["map", "mode", "misc_params"].into_iter().chain(extra) {
        let value = match p.get(key) {
            Json::Obj(_) if !matches!(key, "map" | "mode") => bounded_map(p.get(key)),
            Json::Str(s) if !matches!(key, "map" | "mode") => Json::str(short(s, MAX_VALUE)),
            v => match text_field(v) {
                Some(t) => Json::str(t),
                None => continue,
            },
        };
        put(&mut out, key, value);
    }
    Json::Obj(out)
}

/// `POST /session/v1/session/{id}/instance` (the leader): a new instance hosted by the
/// caller, replacing any earlier one.
pub fn create(world: &World, id: &str, body: &Json) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let l = match led(lan, id) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let mut pairs: Vec<(String, Json)> = Vec::new();
    let instance_id = text_field(body.get("instance_id"))
        .filter(|i| !i.is_empty())
        .unwrap_or_else(encoding::uuid);
    put(&mut pairs, "instance_id", Json::str(instance_id));
    put(
        &mut pairs,
        "host_type",
        Json::str(
            text_field(body.get("host_type"))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "player".into()),
        ),
    );
    put(&mut pairs, "host_player_id", Json::int(player_id(lan.me())));
    put(
        &mut pairs,
        "host_player_uuid",
        Json::str(player_uuid(lan.me())),
    );
    put(&mut pairs, "join_status", Json::str("requested"));
    if let Json::Obj(_) = body.get("instance_startup_params") {
        put(
            &mut pairs,
            "instance_startup_params",
            startup_params(body.get("instance_startup_params"), &defaults()),
        );
    }
    put(&mut pairs, "created", Json::str(now_iso()));
    put(&mut pairs, "instance_health", Json::str("unknown"));
    let instance = bound_instance(Json::Obj(pairs));
    if let Err(r) = store(lan, &l, Some(instance.clone())) {
        return r;
    }
    log!("rallyhere: instance set for session {}", l.id);
    Reply::ok(visible(instance))
}

fn take_obj(pairs: &mut [(String, Json)], key: &str) -> Vec<(String, Json)> {
    pairs
        .iter_mut()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| match std::mem::replace(v, Json::Null) {
            Json::Obj(p) => Some(p),
            _ => None,
        })
        .unwrap_or_default()
}

/// The instance `old` with a PATCH `body` merged in: status, version and match id, and the
/// join parameters (connection strings replaced, custom data merged by key). `locals` are
/// the host's own addresses: each connection string given is marked as the host's own, or
/// not, by its IP.
pub fn patched(old: Vec<(String, Json)>, body: &Json, locals: &[Ipv4Addr]) -> Json {
    let mut pairs = old;
    for key in ["join_status", "version", "match_id"] {
        if let Some(v) = text_field(body.get(key)) {
            put(&mut pairs, key, Json::str(v));
        }
    }
    if let Json::Obj(_) = body.get("join_params") {
        let given = body.get("join_params");
        let mut params = take_obj(&mut pairs, "join_params");
        let mut own: Vec<String> = pairs
            .iter()
            .find(|(k, _)| k == MARK)
            .map(|(_, v)| {
                v.as_arr()
                    .iter()
                    .filter_map(|f| f.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        for key in CONN {
            if let Some(v) = given.get(key).as_str() {
                put(&mut params, key, Json::str(v));
                own.retain(|f| f != key);
                if owns(v, locals) {
                    own.push(key.to_string());
                }
            }
        }
        if let Json::Obj(custom) = given.get("custom_data") {
            let mut merged = take_obj(&mut params, "custom_data");
            for (k, v) in custom {
                put(&mut merged, k, v.clone());
            }
            put(&mut params, "custom_data", Json::Obj(merged));
        }
        put(&mut pairs, "join_params", Json::Obj(params));
        put(
            &mut pairs,
            MARK,
            Json::Arr(own.into_iter().map(Json::str).collect()),
        );
    }
    bound_instance(Json::Obj(pairs))
}

fn local_addrs_with(mut locals: Vec<Ipv4Addr>, own_vip: Option<Ipv4Addr>) -> Vec<Ipv4Addr> {
    if let Some(vip) = own_vip
        && !locals.contains(&vip)
    {
        locals.push(vip);
    }
    locals
}

fn local_addrs() -> Vec<Ipv4Addr> {
    local_addrs_with(
        peerparty_core::local_ipv4(),
        crate::net::vlan::own_virtual_ip(),
    )
}

/// `PATCH /session/v1/session/{id}/instance` (the leader): the given fields merged in.
pub fn patch(world: &World, id: &str, body: &Json) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let l = match led(lan, id) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let Some(Json::Obj(old)) = Session::from_lobby(&l).instance else {
        return instance_not_found();
    };
    let instance = patched(old, body, &local_addrs());
    if let Err(r) = store(lan, &l, Some(instance.clone())) {
        return r;
    }
    Reply::ok(visible(instance))
}

/// `GET /session/v1/session/{id}/instance`: the instance, as this copy reaches its host.
pub fn get(world: &World, id: &str, if_none_match: Option<&str>) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let Some(l) = find(lan, id) else {
        return not_found();
    };
    let session = render_for(lan, &l);
    match session.get("instance") {
        i @ Json::Obj(_) => Reply::cached(i.to_string(), if_none_match),
        _ => instance_not_found(),
    }
}

/// `DELETE /session/v1/session/{id}/instance` (the leader).
pub fn delete(world: &World, id: &str) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let l = match led(lan, id) {
        Ok(l) => l,
        Err(r) => return r,
    };
    if Session::from_lobby(&l).instance.is_none() {
        return Reply::err(404, "instance_not_found", "Instance not found.", true);
    }
    if let Err(r) = store(lan, &l, None) {
        return r;
    }
    log!("rallyhere: instance of session {} removed", l.id);
    Reply::empty(204)
}

/// `POST /session/v1/session/{id}/instance/health` (the leader): the host's report of
/// its instance's health, every few seconds.
pub fn health(world: &World, id: &str, body: &Json) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let l = match led(lan, id) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let Some(Json::Obj(mut pairs)) = Session::from_lobby(&l).instance else {
        return instance_not_found();
    };
    if let Some(given) = body.get("instance_id").as_str() {
        let ours = pairs
            .iter()
            .find(|(k, _)| k == "instance_id")
            .and_then(|(_, v)| v.as_str());
        if ours != Some(given) {
            return instance_not_found();
        }
    }
    let Some(health) = text_field(body.get("instance_health")).filter(|h| !h.is_empty()) else {
        return Reply::err(400, "invalid_request", "instance_health is missing.", true);
    };
    let health = short(&health, MAX_TEXT);
    put(&mut pairs, "instance_health", Json::str(health.clone()));
    if let Err(r) = store(lan, &l, Some(Json::Obj(pairs))) {
        return r;
    }
    Reply::ok(Json::obj(vec![(
        "updated_instance_health",
        Json::str(health),
    )]))
}

// ---- connection strings ----

/// Whether a connection string is an address of the host's own PC: an IPv4 `ip:port` whose
/// IP is loopback, unspecified or one of `locals`.
fn owns(conn: &str, locals: &[Ipv4Addr]) -> bool {
    address_in(conn)
        .is_some_and(|(_, ip)| ip.is_loopback() || ip.is_unspecified() || locals.contains(&ip))
}

#[cfg(test)]
mod tests;
