//! URL parsing, hostname sanitization, and SDK path-signature matching for BaaS host learning.

use std::net::IpAddr;

use super::Service;
use crate::util::baas::normalize_host;

const MAX_HOST_LEN: usize = 255;

/// Validates and normalizes an exact hostname eligible for auto-learning.
/// Rejects empty strings, wildcards, invalid DNS characters, localhost, IP literals,
/// and single-label hostnames.
pub fn sanitize_learned_host(raw: &str) -> Option<String> {
    let h = normalize_host(raw);
    if h.is_empty() || h.len() > MAX_HOST_LEN || !h.contains('.') {
        return None;
    }
    if h.contains('*')
        || !h
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return None;
    }
    if h == "localhost" || h.ends_with(".localhost") {
        return None;
    }
    if h.parse::<IpAddr>().is_ok() {
        return None;
    }
    if h.starts_with('.') || h.contains("..") {
        return None;
    }
    Some(h)
}

/// Splits an `http://`, `https://`, `ws://`, or `wss://` URL into `(authority_host, target)`.
pub fn split_http_url(url: &str) -> Option<(&str, &str)> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("wss://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .or_else(|| {
            // Case-insensitive scheme check for mixed-case URLs.
            let (scheme, after) = trimmed.split_once("://")?;
            if scheme.eq_ignore_ascii_case("https")
                || scheme.eq_ignore_ascii_case("http")
                || scheme.eq_ignore_ascii_case("wss")
                || scheme.eq_ignore_ascii_case("ws")
            {
                Some(after)
            } else {
                None
            }
        })?;
    let (authority, target) = match rest.find(['/', '?', '#']) {
        Some(idx) => {
            let auth = &rest[..idx];
            let tail = &rest[idx..];
            if tail.starts_with('/') {
                (auth, tail)
            } else {
                (auth, "/")
            }
        }
        None => (rest, "/"),
    };
    // Strip optional userinfo (`user:pass@host`).
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host_port.is_empty() {
        return None;
    }
    Some((host_port, target))
}

fn segment_match(path: &str, prefix: &str) -> bool {
    if let Some(rest) = path.strip_prefix(prefix) {
        rest.is_empty() || rest.starts_with('/')
    } else {
        false
    }
}

/// Matches a request target (path + optional `?query`) against unambiguous SDK signatures.
pub fn match_signature(target: &str, is_active: impl Fn(Service) -> bool) -> Option<Service> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    if is_active(Service::Nakama) {
        let nakama_hit = path.starts_with("/v2/account/authenticate/")
            || segment_match(path, "/v2/account")
            || path.starts_with("/v2/rpc/")
            || segment_match(path, "/v2/match")
            || segment_match(path, "/v2/storage")
            || segment_match(path, "/v2/leaderboard")
            || segment_match(path, "/v2/channel")
            || segment_match(path, "/v2/friend")
            || segment_match(path, "/v2/group")
            || segment_match(path, "/v2/party")
            || (path == "/ws" && query.split('&').any(|kv| kv.starts_with("token=")));
        if nakama_hit {
            return Some(Service::Nakama);
        }
    }

    if is_active(Service::BrainCloud) && segment_match(path, "/dispatcherv2") {
        return Some(Service::BrainCloud);
    }

    if is_active(Service::Colyseus)
        && (path.starts_with("/matchmake/joinOrCreate/")
            || path.starts_with("/matchmake/create/")
            || path.starts_with("/matchmake/join/")
            || path.starts_with("/matchmake/joinById/")
            || path.starts_with("/matchmake/reconnect/"))
    {
        return Some(Service::Colyseus);
    }

    if is_active(Service::AccelByte)
        && (path.starts_with("/iam/v3/oauth/") || path.starts_with("/session/v1/public/"))
    {
        return Some(Service::AccelByte);
    }

    if is_active(Service::LootLocker)
        && (path.starts_with("/game/v2/session/") || path.starts_with("/game/v1/player/"))
    {
        return Some(Service::LootLocker);
    }

    if is_active(Service::Beamable)
        && (path.starts_with("/basic/accounts/") || path.starts_with("/object/accounts/"))
    {
        return Some(Service::Beamable);
    }

    if is_active(Service::Pragma)
        && (path.starts_with("/v1/account/") || path.starts_with("/v1/game/"))
    {
        return Some(Service::Pragma);
    }

    None
}
