//! URIs, positional audio fade/pan math, and LAN wire messages for Vivox.

use crate::voice;

pub(super) const ROOM_PREFIX: &str = "vivox:";
/// Room data: an account introduction, and a speaker position.
pub(super) const HELLO: u8 = b'H';
pub(super) const POSITION: u8 = b'P';
/// The keys (and names) of Vivox's two default entries in a device list.
pub(super) const DEFAULT_SYSTEM: &str = "Default System Device";
pub(super) const DEFAULT_COMMUNICATION: &str = "Default Communication Device";

/// The domain of a channel or account URI (after its `@`).
pub(super) fn domain_of(uri: &str) -> &str {
    uri.rsplit_once('@').map(|(_, d)| d).unwrap_or("")
}

/// The URI Unity's package builds for an account (`AccountId.ToString`): its account
/// name is `.issuer.name.` or `.issuer.name.env.`.
pub(super) fn account_uri(name: &str, domain: &str) -> String {
    if name.starts_with("sip:") {
        return name.to_string();
    }
    format!("sip:{name}@{domain}")
}

/// `.issuer.name.` from `sip:.issuer.name.@domain`.
pub(super) fn account_name_of(uri: &str) -> String {
    let u = uri.strip_prefix("sip:").unwrap_or(uri);
    u.split('@').next().unwrap_or_default().to_string()
}

/// A channel's room: the URI without its positional properties, so copies agree.
pub(super) fn room_of(uri: &str) -> String {
    let base = match (uri.find("!p-"), uri.rfind('@')) {
        (Some(p), Some(at)) if p < at => format!("{}{}", &uri[..p], &uri[at..]),
        _ => uri.to_string(),
    };
    format!("{ROOM_PREFIX}{base}")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Props {
    pub(super) audible: f64,
    pub(super) conversational: f64,
    pub(super) rolloff: f64,
    /// AudioFadeModel: 1 inverse, 2 linear, 3 exponential (by distance).
    pub(super) model: i32,
}

/// A positional channel's properties (`...!p-32-1-1.000-1@domain`), or None for any
/// other channel.
pub(super) fn props_of(uri: &str) -> Option<Props> {
    if !uri.starts_with("sip:confctl-d-") {
        return None;
    }
    let start = uri.find("!p-")? + 3;
    let end = uri.rfind('@').filter(|&e| e > start).unwrap_or(uri.len());
    let mut parts = uri[start..end].split('-');
    let p0 = parts.next()?;
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    let p3 = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Props {
        audible: p0.parse().ok()?,
        conversational: p1.parse().ok()?,
        rolloff: p2.parse().ok()?,
        model: p3.parse().ok()?,
    })
}

/// How loud a speaker `distance` away is, 0 to 1: the channel's fade model, clamped
/// (full volume within the conversational distance, silence past the audible one).
pub(super) fn fade(p: &Props, distance: f64) -> f64 {
    if !distance.is_finite() || distance > p.audible {
        return 0.0;
    }
    let c = p.conversational.max(0.001);
    let d = distance.max(c);
    let g = match p.model {
        2 => 1.0 - p.rolloff * (d - c) / (p.audible - c).max(0.001),
        3 => (d / c).powf(-p.rolloff),
        _ => c / (c + p.rolloff * (d - c)),
    };
    if g.is_finite() {
        g.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub(super) fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Where a speaker is for a listener facing `at` with `up` overhead: -1 (left) to 1
/// (right). Unity's axes are left-handed (x right, y up, z forward), so the listener's
/// right is up x at. 0 when the facing gives no right (Unity sends at = up when the
/// game turns panning off) or the speaker is where the listener is.
pub(super) fn pan(listener: [f64; 3], at: [f64; 3], up: [f64; 3], speaker: [f64; 3]) -> f64 {
    let right = cross(up, at);
    let r = distance(right, [0.0; 3]);
    let rel = [
        speaker[0] - listener[0],
        speaker[1] - listener[1],
        speaker[2] - listener[2],
    ];
    let d = distance(rel, [0.0; 3]);
    if !(r > 1e-6 && d > 1e-6) {
        return 0.0;
    }
    let p = (rel[0] * right[0] + rel[1] * right[1] + rel[2] * right[2]) / (r * d);
    if p.is_finite() {
        p.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

pub(super) fn hello(name: &str, display: &str) -> Vec<u8> {
    let mut m = vec![HELLO];
    m.extend_from_slice(name.as_bytes());
    m.push(b'\n');
    m.extend_from_slice(display.as_bytes());
    m
}

/// (account name, display name) from a hello.
pub(super) fn parse_hello(b: &[u8]) -> Option<(String, String)> {
    let text = std::str::from_utf8(b.strip_prefix(&[HELLO])?).ok()?;
    let (name, display) = text.split_once('\n').unwrap_or((text, ""));
    if name.is_empty()
        || name.len() > 256
        || display.len() > 256
        || name.contains(['\0', '\r'])
        || name.trim() != name
        || account_name_of(name).is_empty()
        || display.contains('\0')
    {
        return None;
    }
    Some((name.to_string(), display.to_string()))
}

pub(super) fn position_msg(p: [f64; 3]) -> Vec<u8> {
    let mut m = vec![POSITION];
    for v in p {
        m.extend_from_slice(&v.to_le_bytes());
    }
    m
}

pub(super) fn parse_position(b: &[u8]) -> Option<[f64; 3]> {
    let b = b.strip_prefix(&[POSITION])?;
    let chunks = b.as_chunks::<8>().0;
    let [x, y, z] = *chunks else {
        return None;
    };
    if b.len() != 24 {
        return None;
    }
    let p = [
        f64::from_le_bytes(x),
        f64::from_le_bytes(y),
        f64::from_le_bytes(z),
    ];
    p.iter().all(|x| x.is_finite()).then_some(p)
}

/// What a device list's key asks for.
pub(super) fn choice_of(key: &str) -> voice::Choice {
    match key {
        "" | DEFAULT_SYSTEM => voice::Choice::System,
        DEFAULT_COMMUNICATION => voice::Choice::Communications,
        id => voice::Choice::Device(id.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn props_of_requires_exactly_four_fields() {
        let p = props_of("sip:confctl-d-room!p-32-1-1.5-2@example.com");
        assert!(p.is_some());
        if let Some(p) = p {
            assert_eq!(
                (p.audible, p.conversational, p.rolloff, p.model),
                (32.0, 1.0, 1.5, 2)
            );
        }
        assert!(props_of("sip:confctl-d-room!p-32-1-1.5@example.com").is_none());
        assert!(props_of("sip:confctl-d-room!p-32-1-1.5-2-9@example.com").is_none());
        assert!(props_of("sip:other!p-32-1-1.5-2@example.com").is_none());
    }
}
