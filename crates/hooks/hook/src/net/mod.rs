//! The process's one LAN engine, shared by every front end (EOS, Steam).
//!
//! The game key is the exe's name, not an SDK id: Steam and EOS front ends start the
//! engine in whatever order the game happens to call them, and copies on two PCs must
//! still agree on the key.
//!
//! Each front end drains its own event queue from its own tick, so SDK callbacks only
//! run where that SDK runs its own. Whoever ticks first moves new events from the core
//! into every front end's queue.

mod dedicated;
pub(crate) mod dns;
pub(crate) mod ipfwd;
mod version;
pub(crate) mod vlan;

pub use dedicated::{
    HOST_KEY, SERVER_KEY, SERVER_NAME_KEY, companions_of, dedicated, dedicated_by_process,
    has_live_host, is_server_peer, my_companions,
};
pub(crate) use dedicated::{ServerExe, game_key, server_exe};
#[cfg(test)]
use dedicated::{dedicated_early_from, dedicated_for, key_for, parse_host_id};
pub use version::{BUILD_KEY, VERSION_KEY, build_id, peer_at_least, same_build, version};
use version::{Said, check_version};
#[cfg(test)]
use version::{VERSION_LINES, VERSION_PEERS, note_version, says_version, version_numbers};

use peerparty_core::sync::{Condvar, traced::Mutex};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::{Event, Lan};
use peerparty_protocol::catalog;

use crate::log;

pub use peerparty_hook_rt::host::net::Front;

/// A front end's queue keeps at most this many events; the oldest go first.
const QUEUE_LIMIT: usize = 4096;

/// Consolidated runtime state for the process's LAN engine, per-front event queues,
/// presence table, and layer-off/version-logging caches.
///
/// Lock discipline: `queues`, `presence`, `off_needed`, and `seen_versions` are
/// independent leaf mutexes; never hold any of them across LAN I/O or callback dispatch.
fn init_queues() -> Mutex<HashMap<Front, VecDeque<Event>>> {
    Mutex::new("net.queues", HashMap::new())
}

struct NetState {
    lan: OnceLock<Option<Lan>>,
    /// Non-blocking guard serializing `poll_events` + queue insertion so concurrent
    /// callers never drain/deliver LAN events out of order or block on SDK locks.
    polling: AtomicBool,
    queues: LazyLock<Mutex<HashMap<Front, VecDeque<Event>>>>,
    wake: Condvar,
    /// Each front end's part of our LAN presence ("steam", "eos").
    presence: Mutex<BTreeMap<&'static str, Vec<(String, String)>>>,
    dedicated: OnceLock<bool>,
    skip_logged: std::sync::Once,
    /// Turned-off layers this game turned out to need, in the order noticed (`needed_but_off`).
    off_needed: Mutex<Vec<&'static str>>,
    seen_versions: Mutex<VecDeque<Said>>,
}

impl NetState {
    const fn new() -> Self {
        Self {
            lan: OnceLock::new(),
            polling: AtomicBool::new(false),
            queues: LazyLock::new(init_queues),
            wake: Condvar::new(),
            presence: Mutex::new("net.presence", BTreeMap::new()),
            dedicated: OnceLock::new(),
            skip_logged: std::sync::Once::new(),
            off_needed: Mutex::new("net.off_needed", Vec::new()),
            seen_versions: Mutex::new("net.seen_versions", VecDeque::new()),
        }
    }
}

static STATE: NetState = NetState::new();

pub(crate) fn enabled_for(c: &crate::config::HookConfig) -> bool {
    c.process.active && !c.process.share_overlay
}

pub(crate) fn official_servers_for(c: &crate::config::HookConfig) -> bool {
    c.process.active && c.net.official && !c.process.share_overlay
}

pub fn enabled() -> bool {
    enabled_for(crate::config::HookConfig::global())
}

/// The game was started with Official Servers (`PEERPARTY_NETWORK=official`): every
/// networking layer is off (`skip`), every service on its own servers, and the LAN engine
/// never starts. Input, windows, split screen, saves and the overlay still run.
pub fn official_servers() -> bool {
    official_servers_for(crate::config::HookConfig::global())
}

fn core_log(line: &str) {
    log!("{line}");
}

/// Whether `PEERPARTY_SKIP` (a list of `catalog::LAYERS` ids: swap, invite, eos, steam,
/// party, pfmp, playfab, photon, ugs, galaxy, dns, ipfwd, calls, ...) turns off one of
/// PeerParty's layers, for a game that objects to it.
pub fn skip(layer: &str) -> bool {
    let c = crate::config::HookConfig::global();
    STATE.skip_logged.call_once(|| {
        if c.net.official {
            let off: Vec<&str> = catalog::network_layers().map(|l| l.id).collect();
            log!("network: Official Servers: peerparty's networking is off for this game (layers off: {}); every service uses its own servers", off.join(", "));
        }
        if !c.net.skip.is_empty() {
            log!("skipping peerparty layers: {}", c.net.skip.join(", "));
        }
    });
    c.skips(layer)
}

/// The game uses what `layer` covers (it loaded that service's SDK, or looked up its
/// servers): if the player turned the layer off, it's noted for the overlay, which says
/// what that costs and where to turn it back on. Nothing when the layer is on.
pub fn needed_but_off(layer: &'static str) {
    // With Official Servers every networking layer is off by the player's choice: the
    // overlay says that once (`invite::why_not`), not what each layer costs.
    if !skip(layer) || official_servers() {
        return;
    }
    let mut v = crate::sys::lock(&STATE.off_needed);
    if !v.contains(&layer) {
        v.push(layer);
        log!(
            "{layer}: the game uses it, but it's turned off for this game (PEERPARTY_SKIP), so peerparty leaves it alone"
        );
    }
}

/// The turned-off layers that matter in this run, for the overlay: the general ones
/// whenever they're off, a service's only once the game used that service.
pub fn off_layers() -> Vec<&'static str> {
    if official_servers() {
        return Vec::new();
    }
    // The layers that touch every game: whenever one is off, the overlay says so.
    let mut v: Vec<&'static str> = catalog::always_reported_layers()
        .map(|l| l.id)
        .filter(|l| skip(l))
        .collect();
    v.extend(crate::sys::lock(&STATE.off_needed).iter().copied());
    v
}

/// The service layers among `off_layers` (what invites and lobbies travel through).
pub fn services_off() -> Vec<&'static str> {
    crate::sys::lock(&STATE.off_needed).clone()
}

/// The engine, started on first use (only in a game started through PeerParty).
/// The game is exiting: deletes the router port mappings internet play made (their
/// leases would end them anyway). Starts nothing that isn't running.
pub fn on_exit() {
    vlan::on_exit();
    if let Some(Some(l)) = STATE.lan.get() {
        l.release_port_maps();
        // A run started while this one finishes exiting gets this player's slot.
        l.release_slot();
    }
}

pub fn lan() -> Option<&'static Lan> {
    // Official Servers: no LAN engine at all (no beacons, peer connections, internet
    // play or voice), whatever asks for it.
    if !enabled() || official_servers() {
        return None;
    }
    STATE
        .lan
        .get_or_init(|| match Lan::global(&game_key(), dedicated(), core_log) {
            Ok(l) => {
                if l.server() {
                    log!("lan: this copy takes a server slot of its own, not a player's");
                    crate::sys::lock(&STATE.presence)
                        .insert("server", vec![(SERVER_KEY.into(), "1".into())]);
                }
                if let Some(host) = crate::config::HookConfig::global()
                    .process
                    .companion_of
                    .as_deref()
                {
                    log!("lan: companion server of {host}");
                    crate::sys::lock(&STATE.presence)
                        .insert("host", vec![(HOST_KEY.into(), host.into())]);
                }
                crate::saves::learn_lan(&l);
                crate::saves::learn_slot(&l);
                crate::saves::adopt_earlier_ids(&l);
                let build = build_id();
                log!("lan: this copy's game build is {build}");
                crate::sys::lock(&STATE.presence).insert("build", vec![(BUILD_KEY.into(), build)]);
                let version = version();
                log!("lan: this copy is peerparty {version}");
                crate::sys::lock(&STATE.presence)
                    .insert("version", vec![(VERSION_KEY.into(), version)]);
                l.set_presence(
                    crate::sys::lock(&STATE.presence)
                        .values()
                        .flatten()
                        .cloned()
                        .collect(),
                );
                if let Err(err) = std::thread::Builder::new()
                    .name("peerparty-ws2-check".into())
                    .spawn(|| {
                        let mut gap_logged = false;
                        for wait in [0, 1, 3, 10] {
                            std::thread::sleep(std::time::Duration::from_secs(wait));
                            let rewrapped = crate::sys::detour::batch(|| {
                                IPFWD_HOOKS.get().map_or(0, |h| (h.rewrap_patched)())
                                    + dns::rewrap_patched()
                                    + winhttp_guard::rewrap_patched()
                            });
                            if rewrapped > 0 {
                                log!(
                                    "net: cooperatively re-wrapped {rewrapped} patched network hook(s)"
                                );
                            }
                            if !gap_logged
                                && !IPFWD_HOOKS.get().is_some_and(|h| (h.connect_rewrapped)())
                                && connect_patched_by().is_some()
                            {
                                gap_logged = true;
                            }
                        }
                    })
                {
                    log!("net: failed to spawn peerparty-ws2-check thread: {err}");
                }
                Some(l)
            }
            Err(e) => {
                log!("lan could not start: {e}");
                None
            }
        })
        .as_ref()
}

pub(crate) mod winhttp_guard;
mod ws2_check;
use ws2_check::connect_patched_by;

/// The engine if something already started it (never starts it).
pub fn lan_if_started() -> Option<&'static Lan> {
    STATE.lan.get().and_then(|l| l.as_ref())
}

/// The front ends that have subscribed: the SDKs the game uses through PeerParty.
pub fn fronts() -> Vec<Front> {
    let mut f: Vec<Front> = crate::sys::lock(&STATE.queues).keys().copied().collect();
    f.sort_by_key(|f| f.name());
    f
}

/// Replaces one front end's part of our LAN presence; the LAN gets all of them.
pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
    {
        let mut p = crate::sys::lock(&STATE.presence);
        p.insert(source, kv);
    }
    if let Some(lan) = lan() {
        // Snapshot after `lan()` so keys inserted during first-time LAN init
        // (`build`, `version`, `server`, `host`) are never overwritten by a stale copy.
        let all: Vec<(String, String)> = crate::sys::lock(&STATE.presence)
            .values()
            .flatten()
            .cloned()
            .collect();
        lan.set_presence(all);
    }
}

/// Front ends that want events. Events reach only the queues that exist.
pub fn subscribe(front: Front) {
    crate::sys::lock(&STATE.queues).entry(front).or_default();
}

/// Ticks the engine and hands `front` its events, oldest first.
pub fn take(front: Front) -> Vec<Event> {
    let Some(lan) = STATE.lan.get().and_then(|l| l.as_ref()) else {
        return Vec::new();
    };
    poll_and_distribute(lan);
    let mut q = crate::sys::lock(&STATE.queues);
    q.get_mut(&front)
        .map(|q| q.drain(..).collect())
        .unwrap_or_default()
}

/// Waits up to `timeout` for at least one event to be queued for `front`, returning
/// immediately if its queue is already non-empty.
pub fn wait_events(front: Front, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut q = crate::sys::lock(&STATE.queues);
    loop {
        if q.get(&front).is_some_and(|v| !v.is_empty()) {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        q = q.wait_timeout(&STATE.wake, left);
    }
}

/// Ticks the engine and takes from `front`'s queue the first event `want` picks,
/// leaving the rest in place for whoever waits on them. For a queue several waiters
/// share, each on its own thread (PlayFab's web API serves each request on one), where
/// `take` would hand one waiter, and so lose, the others' answers. Events neither
/// `want` nor `others` cares for are dropped; of those `others` keeps, the newest
/// `SHARED_KEEP` stay (an answer nobody waits for any more goes in time).
pub fn take_one(
    front: Front,
    want: impl Fn(&Event) -> bool,
    others: impl Fn(&Event) -> bool,
) -> Option<Event> {
    let lan = STATE.lan.get().and_then(|l| l.as_ref())?;
    poll_and_distribute(lan);
    let mut q = crate::sys::lock(&STATE.queues);
    pick(q.get_mut(&front)?, want, others)
}

const SHARED_KEEP: usize = 64;

fn pick(
    q: &mut VecDeque<Event>,
    want: impl Fn(&Event) -> bool,
    others: impl Fn(&Event) -> bool,
) -> Option<Event> {
    let found = q.iter().position(&want).and_then(|i| q.remove(i));
    q.retain(|e| others(e));
    while q.len() > SHARED_KEEP {
        q.pop_front();
    }
    found
}

/// Ticks the engine and hands its events to the front ends, without being one (the
/// typed-IP forwarder, ipfwd.rs, runs a game with no SDK this way).
pub fn pump() {
    let Some(lan) = STATE.lan.get().and_then(|l| l.as_ref()) else {
        return;
    };
    poll_and_distribute(lan);
}

struct PollGuard<'a>(&'a AtomicBool);

impl<'a> PollGuard<'a> {
    fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for PollGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

enum Target {
    All,
    One(Front),
}

/// Drains newly arrived LAN events and enqueues them onto front-end queues in FIFO order.
///
/// Serialized via a non-blocking guard (`STATE.polling`) so concurrent `take`/`take_one`/`pump`
/// callers never process disjoint `lan.poll()` batches out of order across `ipfwd::event`,
/// `check_version`, `invite::arrived`, and queue insertion, while avoiding any blocking wait
/// that could deadlock with callers holding SDK locks.
fn poll_and_distribute(lan: &Lan) {
    let Some(_guard) = PollGuard::try_acquire(&STATE.polling) else {
        return;
    };
    let events = poll_events(lan);
    if events.is_empty() {
        return;
    }
    let Some(fronts_snap) = events
        .iter()
        .any(|ev| matches!(ev, Event::Invite { .. }))
        .then(fronts)
    else {
        {
            let mut q = crate::sys::lock(&STATE.queues);
            for ev in events {
                enqueue(&mut q, Target::All, ev);
            }
        }
        STATE.wake.notify_all();
        return;
    };
    let routed: Vec<(Target, Event)> = events
        .into_iter()
        .filter_map(|ev| {
            let target = resolve_target(&ev, &fronts_snap)?;
            Some((target, ev))
        })
        .collect();
    if routed.is_empty() {
        return;
    }
    {
        let mut q = crate::sys::lock(&STATE.queues);
        for (target, ev) in routed {
            enqueue(&mut q, target, ev);
        }
    }
    STATE.wake.notify_all();
}

/// Ticks the LAN engine and processes side-effecting events (`ipfwd`, version logging,
/// invite filtering/routing) without holding `STATE.queues`, returning only the events
/// to enqueue onto front-end queues.
fn poll_events(lan: &Lan) -> Vec<Event> {
    lan.tick();
    let fresh = lan.poll();
    let mut out = Vec::with_capacity(fresh.len());
    for ev in fresh {
        if let Some(h) = IPFWD_HOOKS.get() {
            (h.event)(&ev);
        }
        if let Event::PresenceChanged(peer) = &ev {
            check_version(lan, *peer);
        }
        if let Event::Invite {
            from,
            connect,
            lobby,
        } = &ev
        {
            if connect == crate::service_types::JOIN_REQUEST {
                if let Some(h) = INVITE_HOOKS.get() {
                    (h.join_requested)(*from);
                }
                continue;
            }
            if connect == crate::service_types::JOIN_TOGETHER
                || connect == crate::service_types::JOIN_NOWHERE
            {
                if let Some(h) = INVITE_HOOKS.get() {
                    (h.join_answered)(*from, connect);
                }
                continue;
            }
            if let Some(code) = connect.strip_prefix(crate::service_types::CODE_PREFIX) {
                if lobby.is_none() {
                    if let Some(h) = INVITE_HOOKS.get() {
                        (h.code_arrived)(*from, code);
                    }
                    continue;
                }
                // An older copy sent a Photon room code alongside a real lobby: strip
                // the code so the real lobby invite reaches the game.
                let ev = Event::Invite {
                    from: *from,
                    connect: String::new(),
                    lobby: lobby.clone(),
                };
                if already_there("", lobby.as_ref()) {
                    continue;
                }
                if let Some(h) = INVITE_HOOKS.get() {
                    (h.arrived)(&ev);
                }
                out.push(ev);
                continue;
            }
            if already_there(connect, lobby.as_ref()) {
                continue;
            }
            if let Some(h) = INVITE_HOOKS.get() {
                (h.arrived)(&ev);
            }
        }
        out.push(ev);
    }
    out
}

pub(crate) struct InviteNetHooks {
    pub join_requested: fn(peerparty_core::PeerId),
    pub join_answered: fn(peerparty_core::PeerId, &str),
    pub code_arrived: fn(peerparty_core::PeerId, &str),
    pub arrived: fn(&Event),
    pub my_carrier_lobbies: fn(&peerparty_core::Lan) -> Vec<peerparty_core::Lobby>,
    pub is_my_connect: fn(&str) -> bool,
    pub taker: fn(&str, Option<&str>, &[Front]) -> Option<Front>,
}

static INVITE_HOOKS: std::sync::OnceLock<InviteNetHooks> = std::sync::OnceLock::new();

pub(crate) fn register_invite_hooks(hooks: InviteNetHooks) {
    if INVITE_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: net::register_invite_hooks called more than once; ignoring duplicate"
        );
    }
}

pub(crate) struct IpfwdNetHooks {
    pub rewrap_patched: fn() -> usize,
    pub connect_rewrapped: fn() -> bool,
    pub event: fn(&Event),
}

static IPFWD_HOOKS: std::sync::OnceLock<IpfwdNetHooks> = std::sync::OnceLock::new();

pub(crate) fn register_ipfwd_hooks(hooks: IpfwdNetHooks) {
    if IPFWD_HOOKS.set(hooks).is_err() {
        crate::log!("warning: net::register_ipfwd_hooks called more than once; ignoring duplicate");
    }
}

fn enqueue(q: &mut HashMap<Front, VecDeque<Event>>, target: Target, ev: Event) {
    match target {
        Target::All => {
            let len = q.len();
            for (i, queue) in q.values_mut().enumerate() {
                if queue.len() >= QUEUE_LIMIT {
                    queue.pop_front();
                }
                if i + 1 < len {
                    queue.push_back(ev.clone());
                } else {
                    queue.push_back(ev);
                    break;
                }
            }
        }
        Target::One(front) => {
            if let Some(queue) = q.get_mut(&front) {
                if queue.len() >= QUEUE_LIMIT {
                    queue.pop_front();
                }
                queue.push_back(ev);
            }
        }
    }
}

/// Hands an event to the front ends again: an invite the player accepted in the
/// overlay (invite.rs). They pick it up on their next tick.
pub fn redeliver(ev: Event) {
    if let Event::Invite { connect, lobby, .. } = &ev
        && already_there(connect, lobby.as_ref())
    {
        return;
    }
    let target = if matches!(ev, Event::Invite { .. }) {
        let fronts = fronts();
        let Some(t) = resolve_target(&ev, &fronts) else {
            return;
        };
        t
    } else {
        Target::All
    };
    {
        let mut q = crate::sys::lock(&STATE.queues);
        enqueue(&mut q, target, ev);
    }
    STATE.wake.notify_all();
}

/// An invite to a lobby we're already in, or to the place our own rich presence
/// already points at, is dropped: games tend to leave and rejoin on it.
fn already_there(connect: &str, lobby: Option<&peerparty_core::Lobby>) -> bool {
    let Some(lan) = STATE.lan.get().and_then(|l| l.as_ref()) else {
        return false;
    };
    let Some(h) = INVITE_HOOKS.get() else {
        return false;
    };
    let mine = (h.my_carrier_lobbies)(lan);
    let in_lobby = lobby.is_some_and(|l| mine.iter().any(|m| m.id == l.id));
    let in_connect =
        !connect.is_empty() && ((h.is_my_connect)(connect) || mine.iter().any(|m| m.id == connect));
    if in_lobby || in_connect {
        log!("invite ignored: already there ({connect})");
    }
    in_lobby || in_connect
}

/// An invite is accepted through one SDK only, or the game would join twice.
/// Resolved outside `STATE.queues` because `invite::taker` queries SDK front-end locks.
fn resolve_target(ev: &Event, fronts: &[Front]) -> Option<Target> {
    let Event::Invite { connect, lobby, .. } = ev else {
        return Some(Target::All);
    };
    // One front end takes it (invite/mod.rs `taker`): an EOS custom invite or request
    // to join is EOS's alone, a PlayFab lobby's connection string the PlayFab
    // Multiplayer library's; else Steam for a Steam lobby or a connect string the game
    // listens for, then Galaxy's join requests, then EOS's lobbies, sessions and presence.
    let ns = lobby.as_ref().map(|l| l.namespace.as_str());
    (INVITE_HOOKS.get()?.taker)(connect, ns, fronts).map(Target::One)
}

#[cfg(test)]
mod tests;
