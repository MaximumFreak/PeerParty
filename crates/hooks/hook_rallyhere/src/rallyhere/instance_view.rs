//! Pure read-only instance view & connection-string rewriting (leaf module for `session` and `instance`).

use std::borrow::Cow;
use std::net::Ipv4Addr;

use peerparty_core::fwd::Forwarder;
use peerparty_core::{Lan, Lobby, PeerId};

use super::config::InstanceDefaults;
use super::users::player_uuid;
use crate::util::json::Json;

/// The instance's private key naming the connection strings that are the host's own.
pub(super) const MARK: &str = "own_conn";
/// The connection strings of the join parameters.
pub(super) const CONN: [&str; 2] = ["public_conn_str", "private_conn_str"];

#[cfg(test)]
thread_local! {
    /// The defaults a test runs with instead of the config file's.
    pub(super) static TEST_DEFAULTS: std::cell::RefCell<Option<InstanceDefaults>> =
        const { std::cell::RefCell::new(None) };
}

/// The title's instance defaults (`config.json`, else the harvested shape, empty without
/// either).
pub(super) fn defaults() -> Cow<'static, InstanceDefaults> {
    #[cfg(test)]
    if let Some(d) = TEST_DEFAULTS.with(|t| t.borrow().clone()) {
        return Cow::Owned(d);
    }
    Cow::Borrowed(&super::harvest::title_data().instance)
}

/// `pairs[key]` completed with `defaults`: the keys it has are kept, the others added.
fn fill(pairs: &mut Vec<(String, Json)>, key: &str, defaults: &[(String, Json)]) {
    if defaults.is_empty() {
        return;
    }
    match pairs.iter_mut().find(|(k, _)| k == key) {
        Some((_, Json::Obj(have))) => {
            for (k, v) in defaults {
                if !have.iter().any(|(h, _)| h == k) {
                    have.push((k.clone(), v.clone()));
                }
            }
        }
        Some((_, other)) => *other = Json::Obj(defaults.to_vec()),
        None => pairs.push((key.to_string(), Json::Obj(defaults.to_vec()))),
    }
}

/// The instance `instance` with the title's default startup and join parameters filled in
/// for the keys it has not got. Defaults are the config's: never stored in the lobby.
fn complete(instance: Json, d: &InstanceDefaults) -> Json {
    match instance {
        Json::Obj(mut pairs) if !(d.startup.is_empty() && d.join.is_empty()) => {
            fill(&mut pairs, "instance_startup_params", &d.startup);
            fill(&mut pairs, "join_params", &d.join);
            Json::Obj(pairs)
        }
        other => other,
    }
}

/// The instance as a copy shows it: without its private marker, completed with the
/// title's defaults.
pub fn visible(instance: Json) -> Json {
    match instance {
        Json::Obj(pairs) => complete(
            Json::Obj(pairs.into_iter().filter(|(k, _)| k != MARK).collect()),
            &defaults(),
        ),
        other => other,
    }
}

/// The end of a leading `scheme://` in `s` (0 when there is none).
fn scheme_len(s: &str) -> usize {
    match s.find("://") {
        Some(i)
            if i > 0
                && s[..i]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')) =>
        {
            i + 3
        }
        _ => 0,
    }
}

/// Where the IP is in a connection string that is an IPv4 `ip:port` (after an optional
/// scheme, with anything after the port): the byte range of the IP, and the IP.
pub(super) fn address_in(conn: &str) -> Option<(std::ops::Range<usize>, Ipv4Addr)> {
    let start = scheme_len(conn);
    let rest = &conn[start..];
    let colon = rest.find(':')?;
    let ip = rest[..colon].parse::<Ipv4Addr>().ok()?;
    let port_end = rest[colon + 1..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    let port = &rest[colon + 1..colon + 1 + port_end];
    if port.is_empty() || port.len() > 5 || port.parse::<u32>().is_ok_and(|p| p > 65535) {
        return None;
    }
    Some((start..start + colon, ip))
}

/// A connection string for a reader that reaches the host at `to`: an IPv4 `ip:port` has
/// its IP replaced, with its scheme and what follows the port kept; any other string is
/// returned as it is.
pub fn rewrite(conn: &str, to: Ipv4Addr) -> String {
    match address_in(conn) {
        Some((ip, _)) => format!("{}{to}{}", &conn[..ip.start], &conn[ip.end..]),
        None => conn.to_string(),
    }
}

/// The instance `raw` (as the lobby holds it) for a reader that reaches the host at `to`:
/// the strings its host marked as its own rewritten, the marker gone.
pub fn for_reader(raw: &Json, to: Ipv4Addr) -> Json {
    let marked: Vec<&str> = raw
        .get(MARK)
        .as_arr()
        .iter()
        .filter_map(Json::as_str)
        .collect();
    let Json::Obj(pairs) = raw else {
        return raw.clone();
    };
    let out = pairs
        .iter()
        .map(|(k, v)| {
            if k != "join_params" || !matches!(v, Json::Obj(_)) {
                return (k.clone(), v.clone());
            }
            let params = v.as_obj().iter().map(|(pk, pv)| match pv.as_str() {
                Some(s) if CONN.contains(&pk.as_str()) && marked.contains(&pk.as_str()) => {
                    (pk.clone(), Json::str(rewrite(s, to)))
                }
                _ => (pk.clone(), pv.clone()),
            });
            (k.clone(), Json::Obj(params.collect()))
        })
        .collect();
    visible(Json::Obj(out))
}

pub(super) fn reach_with(
    vlan_ip: Option<Ipv4Addr>,
    game_addr: Option<std::net::IpAddr>,
    host: PeerId,
) -> Ipv4Addr {
    if let Some(vip) = vlan_ip {
        return vip;
    }
    match game_addr {
        Some(std::net::IpAddr::V4(v)) => v,
        _ => Forwarder::address_of(host),
    }
}

/// The address that reaches `host` from `lan`'s copy: its virtual LAN IP when active,
/// else its LAN address, or on internet play its stand-in.
fn reach(lan: &Lan, host: PeerId) -> Ipv4Addr {
    let vlan_ip = if crate::net::vlan::active() {
        crate::net::vlan::vlan_ip_for_peer(host)
    } else {
        None
    };
    reach_with(vlan_ip, lan.game_address(host), host)
}

/// The session JSON `session` of lobby `l` as `lan`'s copy answers it: when the instance's
/// host is another member, its own connection strings are rewritten to where it is from
/// here.
pub(super) fn for_viewer_raw(lan: &Lan, l: &Lobby, raw: Option<&Json>, session: Json) -> Json {
    let Some(raw) = raw else {
        return session;
    };
    let uuid = raw.get("host_player_uuid").as_str().unwrap_or_default();
    let Some(host) = l
        .members
        .iter()
        .map(|m| m.id)
        .find(|id| player_uuid(*id).eq_ignore_ascii_case(uuid))
    else {
        return session;
    };
    if host == lan.me() {
        return session;
    }
    let Json::Obj(pairs) = session else {
        return session;
    };
    let to = reach(lan, host);
    Json::Obj(
        pairs
            .into_iter()
            .map(|(k, v)| {
                if k == "instance" {
                    (k, for_reader(raw, to))
                } else {
                    (k, v)
                }
            })
            .collect(),
    )
}
