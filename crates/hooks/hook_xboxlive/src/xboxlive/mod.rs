//! A local stand-in for the Xbox Live web services behind a Microsoft Store (GDK) game's
//! friends screen: social (the friends list), profile (gamertags), userpresence (who is
//! online in which title) and privacy (mute / block lists, permission checks). Under
//! PeerParty the friends are the LAN's players, each online in this title, so a game's
//! "friends online" screen lists them instead of the player's real Xbox friends.
//!
//! The game's own XSAPI keeps running: it signs its requests with the real Xbox user's
//! token (Gaming Services fetches it; nothing here touches it) and sends them through
//! libHttpClient, over XCurl.dll or WinHTTP. Lookups of the intercepted Xbox Live hosts
//! resolve to PeerParty's loopback HTTPS server (`https/`), whose certificate lists their
//! names (`https/tls.rs`) and is trusted inside the game only: WinHTTP's chain check goes
//! through crypt32's hooked `CertGetCertificateChain`, and the GDK's own pin check,
//! `XNetworkingVerifyServerCertificate`, which XCurl and libHttpClient call for every
//! request, passes for that one certificate (`ui.rs`). Unhandled Xbox Live hosts (e.g.
//! achievements, stats, RTA, title storage) continue to Xbox Live.
//!
//! - api.rs: the answers, from a directory of who is on the LAN.
//! - real.rs: privacy requests also go on, as the game signed them, to the real privacy
//!   service: its block and mute lists and the account's limits (a child account's
//!   settings) are merged into the LAN's answers, and kept for Party chat.
//! - winhttp.rs: with `PEERPARTY_HTTP_TRACE=1` (or `PEERPARTY_XBL_TRACE=1`), a trace of
//!   every Xbox Live call the game makes through WinHTTP; curl/ traces XCurl's.
//!
//! XUIDs: each copy learns its player's real XUID from the game's own requests to these
//! hosts (the requester is in the path, `/users/xuid(X)/...`; presence and privacy
//! calls tend to come before the friends screen) and publishes it in LAN presence as
//! `peerparty:xuid` (as party/xbl.rs does for Party games). A LAN player is listed under
//! that XUID; one who hasn't published one yet, or who is signed in to the same Xbox
//! account as this copy (two copies on one PC), gets a stand-in XUID made from their LAN
//! id (`0x0009FFFF` in the top half, out of real XUIDs' range), which only PeerParty's
//! answers (and the EOS layer's account mapping, eos/users.rs) know.
//!
//! On for games that carry a MicrosoftGame.config (GDK), or with
//! `PEERPARTY_XBL=1`; `PEERPARTY_XBL=0` or `PEERPARTY_SKIP=xboxlive` turns it off.

pub mod api;
pub(crate) mod gdk_net;
pub(crate) mod gdk_user;
pub mod mpa;
pub mod mpsd;
pub mod real;
pub mod rta;
pub mod state;
pub mod ui;
pub mod winhttp;

use std::time::{Duration, Instant};

use peerparty_core::{Event, JoinResult, Lobby, PeerId};

pub use state::{XboxLiveState, state};

use crate::https::server::{HttpResponse, Request};
use crate::log;
use crate::net::{self, Front};
use crate::util::json::Json;

/// The hosts PeerParty answers, and the service name `handle` routes on.
pub const HOSTS: &[(&str, &str)] = &[
    ("social.xboxlive.com", "social"),
    ("profile.xboxlive.com", "profile"),
    ("userpresence.xboxlive.com", "userpresence"),
    ("privacy.xboxlive.com", "privacy"),
    ("sessiondirectory.xboxlive.com", "mpsd"),
    ("rta.xboxlive.com", "rta"),
    ("multiplayeractivity.xboxlive.com", "mpa"),
];

/// The service a host (or a `Host` header, port and case aside) is, if it's one of ours.
pub fn service_of(host: &str) -> Option<&'static str> {
    let h = crate::util::baas::normalize_host(host);
    HOSTS.iter().find(|(name, _)| *name == h).map(|(_, s)| *s)
}

/// Whether `host` (a lookup or a Host header) is one of the hosts PeerParty answers.
pub fn is_host(host: &str) -> bool {
    service_of(host).is_some()
}

pub(crate) use crate::sys::lock_order::lock_sdk;

/// Whether the stand-in is on for this game (see the module comment).
pub fn wanted() -> bool {
    net::enabled()
        && !net::skip("xboxlive")
        && match crate::config::HookConfig::global().sdk.xbl {
            Some(on) => on,
            None => title().is_some(),
        }
}

/// The address a lookup of `host` resolves to instead, or None to leave it alone.
pub fn redirect(host: &str) -> Option<String> {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    service_of(&h)?;
    if !wanted() {
        return None;
    }
    let ip = crate::https::server()?;
    crate::log::throttled_key(("xboxlive redirect", &h), 2, |n| {
        log!("xboxlive {h} -> {ip} (PeerParty's Xbox Live friends, from the LAN) n={n}")
    });
    Some(ip.to_string())
}

/// The title, from the package's MicrosoftGame.config.
#[derive(Clone, Debug, PartialEq)]
pub struct Title {
    /// Hex title ID from `MicrosoftGame.config`.
    pub id: u32,
    /// Display name from `DefaultDisplayName`, if non-resource.
    pub name: String,
}

/// Maximum size accepted for `MicrosoftGame.config` (1 MiB).
const MAX_CONFIG_BYTES: usize = 1 << 20;

fn read_config_bounded(path: &std::path::Path) -> Option<String> {
    crate::util::local_store::read_to_string_bounded(path, MAX_CONFIG_BYTES as u64).ok()
}

/// This game's title (checked once): the MicrosoftGame.config in the exe's folder or one
/// of its parents (a packaged game's root).
pub fn title() -> Option<&'static Title> {
    state()
        .title
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let config = exe
                .ancestors()
                .skip(1)
                .take(6)
                .map(|d| d.join("MicrosoftGame.config"))
                .find(|p| p.is_file())?;
            let t = parse_config(&read_config_bounded(&config)?)?;
            log!(
                "xboxlive: {} is title {:08X} ({})",
                config.display(),
                t.id,
                t.name
            );
            Some(t)
        })
        .as_ref()
}

/// `<TitleId>66CF167C</TitleId>` and `<ShellVisuals DefaultDisplayName="...">`.
fn parse_config(xml: &str) -> Option<Title> {
    let id = xml
        .split("<TitleId>")
        .nth(1)?
        .split("</TitleId>")
        .next()?
        .trim();
    let id = id
        .strip_prefix("0x")
        .or_else(|| id.strip_prefix("0X"))
        .unwrap_or(id);
    let id = u32::from_str_radix(id, 16).ok()?;
    let name = xml
        .split("DefaultDisplayName=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .filter(|s| !s.starts_with("ms-resource:"))
        .unwrap_or_default()
        .to_string();
    Some(Title { id, name })
}

// ---- XUIDs ----

const XUID_KEY: &str = "peerparty:xuid";
const STAND_IN_HIGH: u64 = 0x0009_FFFF_0000_0000;

/// This copy's player's XUID, once a request has shown it.
pub fn my_xuid() -> Option<u64> {
    state().my_xuid()
}

/// Notes the player's XUID (the first one seen sticks) and publishes it on the LAN.
pub fn learn(xuid: u64) {
    if !state().learn_xuid(xuid) {
        return;
    }
    log!("xboxlive: this copy's Xbox user is xuid {xuid}; it goes out in LAN presence");
    net::set_presence("xboxlive", vec![(XUID_KEY.into(), xuid.to_string())]);
}

/// Splits a URL path on `/` into `out` without allocating.
/// Returns `None` if the path has more segments than `out.len()`, so callers
/// never falsely match a truncated prefix of a longer route.
pub(crate) fn split_route<'a, 'b, const N: usize>(
    path: &'a str,
    out: &'b mut [&'a str; N],
) -> Option<&'b [&'a str]> {
    let mut n = 0;
    for seg in path.trim_matches('/').split('/') {
        let slot = out.get_mut(n)?;
        *slot = seg;
        n += 1;
    }
    Some(&out[..n])
}

/// The requester's XUID in a request to `host`, for the requests whose path names the
/// player making them (their own friends, presence, privacy lists, achievements).
pub fn own_xuid_in(host: &str, path: &str) -> Option<u64> {
    let path = path.split('?').next().unwrap_or_default();
    let mut it = path.trim_matches('/').split('/');
    let host = host
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches('.');
    let (s0, s1, s2, s3, s4, s5) = (
        it.next(),
        it.next(),
        it.next(),
        it.next(),
        it.next(),
        it.next(),
    );
    let extra = it.next().is_some();
    let mine = match (s0, s1, s2, s3, s4, s5, extra) {
        (Some("users"), Some(_), Some("people"), None, None, None, false) => {
            host.eq_ignore_ascii_case("social.xboxlive.com")
        }
        (
            Some("users"),
            Some(_),
            Some("profile"),
            Some("settings"),
            Some("people"),
            Some(_),
            false,
        ) => host.eq_ignore_ascii_case("profile.xboxlive.com"),
        (Some("users"), Some(_), Some("devices"), Some("current"), ..)
        | (Some("users"), Some(_), Some("groups"), Some(_), None, None, false) => {
            host.eq_ignore_ascii_case("userpresence.xboxlive.com")
        }
        (Some("users"), Some(_), Some("people"), Some("avoid" | "mute"), None, None, false)
        | (Some("users"), Some(_), Some("permission"), Some("validate"), None, None, false) => {
            host.eq_ignore_ascii_case("privacy.xboxlive.com")
        }
        (Some("users"), Some(_), Some("achievements"), ..) => {
            host.eq_ignore_ascii_case("achievements.xboxlive.com")
        }
        _ => false,
    };
    if mine && let Some(seg) = s1 {
        return api::parse_xuid(seg);
    }
    None
}

/// Like [`own_xuid_in`], plus method-gated paths where only mutating calls are guaranteed
/// to name the requester (e.g. MPA `PUT`/`DELETE /titles/{titleId}/users/{xuid}/activities`,
/// whereas `GET` on the same path can query another player).
pub fn own_xuid_for(method: &str, host: &str, path: &str) -> Option<u64> {
    if let Some(x) = own_xuid_in(host, path) {
        return Some(x);
    }
    if !(method.eq_ignore_ascii_case("PUT") || method.eq_ignore_ascii_case("DELETE")) {
        return None;
    }
    let path = path.split('?').next().unwrap_or_default();
    let mut buf = [""; 5];
    let segs = split_route(path, &mut buf).unwrap_or(&[]);
    let host = host
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches('.');
    if host.eq_ignore_ascii_case("multiplayeractivity.xboxlive.com")
        && let ["titles", _, "users", user_seg, "activities"] = segs
    {
        return mpa::parse_user_id(user_seg);
    }
    None
}

/// A stand-in XUID for a LAN player, from their LAN id.
fn stand_in(peer: PeerId) -> u64 {
    STAND_IN_HIGH
        | u64::from(u32::from_le_bytes([
            peer.0[0], peer.0[1], peer.0[2], peer.0[3],
        ]))
}

/// The XUID a LAN player is listed under (see the module comment): their stand-in when
/// they publish none, ours, or one another LAN player also publishes (two copies signed
/// in to one account), so no two players ever share a XUID here.
fn xuid_given(peer: PeerId, published: Option<u64>, mine: Option<u64>, shared: bool) -> u64 {
    match published {
        Some(x) if x != 0 && Some(x) != mine && !shared => x,
        _ => stand_in(peer),
    }
}

fn published_xuid(lan: &peerparty_core::Lan, peer: PeerId) -> Option<u64> {
    lan.presence_value(peer, XUID_KEY)
        .and_then(|v| v.parse().ok())
}

fn log_xuid_clash(peer: PeerId, published: Option<u64>, shared: bool) {
    crate::log::throttled_key(("xboxlive clash", peer), 1, |_| {
        log!(
            "xboxlive: XUID clash: a LAN player publishes xuid {}, which {} also uses; listed under stand-in {} here",
            published.unwrap_or(0),
            if shared {
                "another LAN player"
            } else {
                "this copy"
            },
            stand_in(peer)
        )
    });
}

/// Returns the XUID representing `peer`, falling back to a deterministic stand-in on missing or clashing IDs.
pub fn xuid_of(peer: PeerId) -> u64 {
    let lan = net::lan();
    if lan.is_some_and(|l| l.me() == peer) {
        return my_xuid().unwrap_or_else(|| stand_in(peer));
    }
    let published = lan.and_then(|l| published_xuid(l, peer));
    let shared = published.is_some_and(|x| {
        lan.is_some_and(|l| {
            l.peers()
                .into_iter()
                .any(|(q, _)| q != peer && published_xuid(l, q) == Some(x))
        })
    });
    let mine = my_xuid();
    if published.is_some_and(|x| shared || Some(x) == mine) {
        log_xuid_clash(peer, published, shared);
    }
    xuid_given(peer, published, mine, shared)
}

/// The LAN player (or this copy) listed under `xuid`.
pub fn peer_of(xuid: u64) -> Option<PeerId> {
    if xuid == 0 {
        return None;
    }
    let lan = net::lan()?;
    let me = lan.me();
    let mine = my_xuid();
    if xuid == mine.unwrap_or_else(|| stand_in(me)) {
        return Some(me);
    }
    let entries: Vec<(PeerId, Option<u64>)> = lan
        .peers()
        .into_iter()
        .filter(|(p, _)| *p != me)
        .map(|(p, _)| (p, published_xuid(lan, p)))
        .collect();
    for &(peer, published) in &entries {
        if published != Some(xuid) && stand_in(peer) != xuid {
            continue;
        }
        let shared = published.is_some_and(|x| {
            entries
                .iter()
                .any(|&(q, q_pub)| q != peer && q_pub == Some(x))
        });
        if published.is_some_and(|x| shared || Some(x) == mine) {
            log_xuid_clash(peer, published, shared);
        }
        if xuid_given(peer, published, mine, shared) == xuid {
            return Some(peer);
        }
    }
    None
}

fn directory() -> api::Directory {
    let lan = net::lan();
    let me = api::Player {
        xuid: lan
            .map(|l| xuid_of(l.me()))
            .unwrap_or_else(|| my_xuid().unwrap_or(0)),
        name: lan.map(|l| l.name().to_string()).unwrap_or_default(),
        quiet: false,
    };
    // The same switch that keeps PeerParty's own voice rooms from public players.
    let quiet = |l: &peerparty_core::Lan, p: PeerId| {
        !l.public_voice() && l.peer_trust(p) == Some(peerparty_core::Trust::Public)
    };
    let peers = lan
        .map(|l| {
            l.peers()
                .into_iter()
                .map(|(p, name)| api::Player {
                    xuid: xuid_of(p),
                    name,
                    quiet: quiet(l, p),
                })
                .collect()
        })
        .unwrap_or_default();
    let (title_id, title_name) = title().map(|t| (t.id, t.name.clone())).unwrap_or_default();
    api::Directory {
        me,
        peers,
        title_id,
        title_name,
        now: crate::util::time::now_iso(),
    }
}

/// A path with its digits folded, for throttling log lines per kind of request.
pub fn shape(path: &str) -> String {
    let path = path.split('?').next().unwrap_or_default();
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Answers one request to an Xbox Live host as a typed HTTP response.
pub fn handle(req: &Request) -> HttpResponse {
    let host = req.header("Host").unwrap_or_default().to_ascii_lowercase();
    let Some(service) = service_of(&host) else {
        return HttpResponse::empty(404);
    };
    if net::lan().is_none() {
        return HttpResponse::empty(503);
    }
    if let Some(x) = own_xuid_for(&req.method, &host, &req.path) {
        learn(x);
    }
    let body = Json::parse(&String::from_utf8_lossy(&req.body)).unwrap_or(Json::Null);
    let resp = match service {
        "mpsd" => mpsd::handle(req, &body),
        "mpa" => mpa::handle(&req.method, &req.path, &body).into(),
        _ => {
            let (status, mut out) =
                api::route(service, &req.method, &req.path, &body, &directory());
            if service == "privacy"
                && status == 200
                && let Some((200, real_answer)) = real::ask(req)
            {
                real::learn(&req.method, &req.path, &body, &real_answer);
                if let Some(merged) = api::merge_privacy(&req.method, &req.path, &out, &real_answer)
                {
                    out = merged;
                }
            }
            HttpResponse::json(status, out)
        }
    };
    let status = resp.status;
    let shape = shape(&req.path);
    crate::log::throttled_key(("xboxlive", &req.method, &host, &shape, &status), 3, |n| {
        log!("xboxlive {} {host}{shape} -> {status} n={n}", req.method);
    });
    if status == 404 {
        crate::log::throttled_key(("xboxlive unanswered", &host, &shape), 1, |_| {
            log!(
                "xboxlive: no LAN answer for {} {host}{} (body {} bytes); the game gets 404",
                req.method,
                req.path,
                req.body.len()
            );
        });
    }
    resp
}

// ---- LAN event pump for MPSD ----

/// Maximum number of completed searches or joins retained in `Waits`.
const MAX_WAITS: usize = 64;

/// Results of LAN searches and joins, handed from the pump to waiting MPSD requests.
#[derive(Default)]
pub(crate) struct Waits {
    searches: std::collections::HashMap<u64, Vec<Lobby>>,
    search_order: std::collections::VecDeque<u64>,
    joins: std::collections::HashMap<String, JoinResult>,
    join_order: std::collections::VecDeque<String>,
}

impl Waits {
    fn record_search(&mut self, search: u64, results: Vec<Lobby>) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.searches,
            &mut self.search_order,
            search,
            results,
            MAX_WAITS,
            true,
        );
    }

    fn take_search(&mut self, search: u64) -> Option<Vec<Lobby>> {
        let val = self.searches.remove(&search)?;
        self.search_order.retain(|k| *k != search);
        Some(val)
    }

    fn record_join(&mut self, lobby: String, result: JoinResult) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.joins,
            &mut self.join_order,
            lobby,
            result,
            MAX_WAITS,
            true,
        );
    }

    fn take_join(&mut self, lobby: &str) -> Option<JoinResult> {
        let val = self.joins.remove(lobby)?;
        self.join_order.retain(|k| k != lobby);
        Some(val)
    }
}

/// Starts (once) the thread that drains LAN events for Xbox Live MPSD and pushes RTA
/// shoulder taps when tracked sessions change.
pub(crate) fn start_pump() {
    state().pump_started.get_or_init(|| {
        net::subscribe(Front::XboxLive);
        std::thread::spawn(|| {
            loop {
                let events = net::take(Front::XboxLive);
                let mut touched = Vec::new();
                for ev in events {
                    match ev {
                        Event::SearchDone { search, results } => {
                            let (m, cv) = &state().waits;
                            let mut w = m.lock();
                            w.record_search(search, results);
                            cv.notify_all();
                        }
                        Event::JoinDone { lobby, result } => {
                            let (m, cv) = &state().waits;
                            let mut w = m.lock();
                            w.record_join(lobby.clone(), result);
                            cv.notify_all();
                            touched.push(lobby);
                        }
                        Event::LobbyUpdated { lobby }
                        | Event::MemberUpdated { lobby, .. }
                        | Event::MemberStatus { lobby, .. } => {
                            touched.push(lobby);
                        }
                        Event::PeerLeft(_) => touched.extend(mpsd::tracked()),
                        _ => {}
                    }
                }
                touched.sort();
                touched.dedup();
                for id in touched {
                    mpsd::on_lobby_change(&id);
                }
                net::wait_events(Front::XboxLive, Duration::from_millis(50));
            }
        });
    });
}

/// Runs a LAN search and waits for its results (at most `wait`).
pub(crate) fn search(query: peerparty_core::Query, wait: Duration) -> Vec<Lobby> {
    let Some(lan) = net::lan() else {
        return Vec::new();
    };
    start_pump();
    let id = lan.search(query);
    let (m, cv) = &state().waits;
    let deadline = Instant::now() + wait;
    let mut w = m.lock();
    loop {
        if let Some(r) = w.take_search(id) {
            return r;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            log!("xboxlive: LAN search timed out");
            return Vec::new();
        }
        w = w.wait_timeout(cv, left);
    }
}

/// Waits for a LAN join to finish.
pub(crate) fn wait_join(lobby: &str, wait: Duration) -> JoinResult {
    let (m, cv) = &state().waits;
    let deadline = Instant::now() + wait;
    let mut w = m.lock();
    loop {
        if let Some(r) = w.take_join(lobby) {
            return r;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return JoinResult::TimedOut;
        }
        w = w.wait_timeout(cv, left);
    }
}

/// Forgets a stale join result before starting a new join.
pub(crate) fn clear_join(lobby: &str) {
    crate::sys::lock(&state().waits.0).take_join(lobby);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_the_xboxlive_multiplayer_and_social_services() {
        assert_eq!(service_of("social.xboxlive.com"), Some("social"));
        assert_eq!(service_of("Profile.XboxLive.com:443"), Some("profile"));
        assert_eq!(
            service_of("userpresence.xboxlive.com."),
            Some("userpresence")
        );
        assert_eq!(service_of("privacy.xboxlive.com"), Some("privacy"));
        assert_eq!(service_of("sessiondirectory.xboxlive.com"), Some("mpsd"));
        assert_eq!(service_of("rta.xboxlive.com"), Some("rta"));
        assert_eq!(service_of("multiplayeractivity.xboxlive.com"), Some("mpa"));
        for real in [
            "achievements.xboxlive.com",
            "userstats.xboxlive.com",
            "xboxlive.com",
        ] {
            assert_eq!(service_of(real), None, "{real} stays on Xbox Live");
        }
    }

    #[test]
    fn learns_the_requester_from_their_own_requests() {
        assert_eq!(
            own_xuid_in(
                "social.xboxlive.com",
                "/users/xuid(2533274812345678)/people?view=FriendList"
            ),
            Some(2533274812345678)
        );
        assert_eq!(
            own_xuid_in(
                "userpresence.xboxlive.com",
                "/users/xuid(7)/devices/current/titles/current"
            ),
            Some(7)
        );
        assert_eq!(
            own_xuid_in("privacy.xboxlive.com", "/users/xuid(7)/permission/validate"),
            Some(7)
        );
        assert_eq!(
            own_xuid_in(
                "achievements.xboxlive.com",
                "/users/xuid(7)/achievements?titleId=1&maxItems=100"
            ),
            Some(7)
        );
        assert_eq!(
            own_xuid_in(
                "profile.xboxlive.com.",
                "/users/xuid(7)/profile/settings/people/People?settings=Gamertag"
            ),
            Some(7)
        );
        assert_eq!(
            own_xuid_in(
                "userpresence.xboxlive.com:443",
                "/users/xuid(7)/groups/People?level=all"
            ),
            Some(7)
        );
        assert_eq!(
            own_xuid_for(
                "PUT",
                "multiplayeractivity.xboxlive.com",
                "/titles/305419896/users/2533274812345678/activities"
            ),
            Some(2533274812345678)
        );
        assert_eq!(
            own_xuid_for(
                "DELETE",
                "multiplayeractivity.xboxlive.com",
                "/titles/305419896/users/2533274812345678/activities"
            ),
            Some(2533274812345678)
        );
        // GET on MPA activities can query another player, so never learn from it.
        assert_eq!(
            own_xuid_for(
                "GET",
                "multiplayeractivity.xboxlive.com",
                "/titles/305419896/users/2533274812345678/activities"
            ),
            None
        );
        assert_eq!(
            own_xuid_in(
                "multiplayeractivity.xboxlive.com",
                "/titles/305419896/users/2533274812345678/activities"
            ),
            None
        );
        // Someone else's presence, a batch, or another host: no.
        assert_eq!(
            own_xuid_in("userpresence.xboxlive.com", "/users/xuid(7)?level=all"),
            None
        );
        assert_eq!(
            own_xuid_in("profile.xboxlive.com", "/users/batch/profile/settings"),
            None
        );
        assert_eq!(own_xuid_in("social.xboxlive.com", "/users/me/people"), None);
    }

    #[test]
    fn players_keep_their_real_xuid_unless_it_is_ours() {
        let peer = PeerId([0x78, 0x56, 0x34, 0x12, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9]);
        assert_eq!(
            xuid_given(peer, Some(2533274800000002), Some(2533274800000001), false),
            2533274800000002
        );
        assert_eq!(
            xuid_given(peer, Some(2533274800000002), Some(2533274800000001), true),
            0x0009_FFFF_1234_5678,
            "shared with another LAN player"
        );
        // Same Xbox account on both copies, or nothing published yet: a stand-in.
        assert_eq!(
            xuid_given(peer, Some(2533274800000001), Some(2533274800000001), false),
            0x0009_FFFF_1234_5678
        );
        assert_eq!(xuid_given(peer, None, None, false), 0x0009_FFFF_1234_5678);
    }

    #[test]
    fn reads_the_title_from_microsoftgame_config() {
        let xml = r#"<Game><ShellVisuals DefaultDisplayName="Sample Game" PublisherDisplayName="Contoso" /><TitleId>12345678</TitleId></Game>"#;
        assert_eq!(
            parse_config(xml),
            Some(Title {
                id: 0x12345678,
                name: "Sample Game".into()
            })
        );
        assert_eq!(
            parse_config(r#"<Game><TitleId>0x12345678</TitleId></Game>"#),
            Some(Title {
                id: 0x12345678,
                name: String::new()
            })
        );
        assert_eq!(parse_config("<Game/>"), None);
        assert_eq!(
            shape("/users/xuid(2533274812345678)/people?view=All"),
            "/users/xuid(#)/people"
        );
    }

    #[test]
    fn waits_evicts_oldest_not_all() {
        let mut w = Waits::default();
        for i in 0..MAX_WAITS as u64 {
            w.record_search(i, Vec::new());
            w.record_join(format!("l-{i}"), JoinResult::Ok);
        }
        w.record_search(0, Vec::new());
        w.record_join("l-0".into(), JoinResult::Ok);
        w.record_search(MAX_WAITS as u64, Vec::new());
        w.record_join(format!("l-{MAX_WAITS}"), JoinResult::Ok);

        assert_eq!(w.searches.len(), MAX_WAITS);
        assert!(w.searches.contains_key(&0));
        assert!(!w.searches.contains_key(&1));
        assert!(w.searches.contains_key(&(MAX_WAITS as u64)));

        assert_eq!(w.joins.len(), MAX_WAITS);
        assert!(w.joins.contains_key("l-0"));
        assert!(!w.joins.contains_key("l-1"));
        assert!(w.joins.contains_key(&format!("l-{MAX_WAITS}")));
    }

    #[test]
    fn own_xuid_helpers_handle_mixed_case_short_and_utf8_hosts() {
        let xuid = 2533274790395904u64;
        assert_eq!(
            own_xuid_in(
                "SOCIAL.XBOXLIVE.COM:443",
                &format!("/users/xuid({xuid})/people?maxItems=10")
            ),
            Some(xuid)
        );
        assert_eq!(
            own_xuid_in(
                "Profile.XboxLive.Com.",
                &format!("/users/xuid({xuid})/profile/settings/people/x")
            ),
            Some(xuid)
        );
        assert_eq!(own_xuid_in("", "/users/xuid(1)/people"), None);
        assert_eq!(
            own_xuid_in("café.xboxlive.com", "/users/xuid(1)/people"),
            None
        );
        assert_eq!(
            own_xuid_for(
                "put",
                "MULTIPLAYERACTIVITY.XBOXLIVE.COM.",
                &format!("/titles/1234/users/{xuid}/activities")
            ),
            Some(xuid)
        );
        assert_eq!(
            own_xuid_for(
                "GET",
                "multiplayeractivity.xboxlive.com",
                &format!("/titles/1234/users/{xuid}/activities")
            ),
            None
        );
    }

    #[test]
    fn split_route_exact_empty_and_overflow_none() {
        let mut buf = [""; 3];
        assert_eq!(split_route("/", &mut buf), Some(&[""][..]));
        assert_eq!(split_route("/a/b/c/", &mut buf), Some(&["a", "b", "c"][..]));
        assert_eq!(split_route("/a/b/c/d", &mut buf), None);
        assert_eq!(split_route("a/b", &mut buf), Some(&["a", "b"][..]));
    }
}
