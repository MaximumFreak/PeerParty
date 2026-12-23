//! LAN invites, for games with an invite button and for games without one.
//!
//! An invite carries where to go: the game's Steam rich presence `connect` string (what
//! a Steam friend joining us would get) or its EOS presence join info, and/or the EOS
//! lobby or session or Steam lobby we're in. The receiving
//! copy accepts it through whichever SDK the game listens on (see net.rs).
//!
//! Without an in-game invite button, any of these invites every other player of this game
//! to where we are:
//! - the overlay's "Invite everyone" button (a command over ipc.rs).
//! - `peerparty --invite` (for a keyboard hotkey, e.g. from AutoHotkey), which sets the
//!   named event `Local\peerparty.invite`.
//! - the launcher's "Invite local players" button, for the game that was in front.
//!
//! A game that never publishes where to join (no Steam rich presence `connect`, no SDK
//! lobby PeerParty can hand over) but sends invites of its own (its friends list, through
//! Steam's InviteUserToGame) shows PeerParty what an invite looks like: when that invite
//! names the lobby the game is in (a Unity lobby's id, say), it's kept for this game
//! (`%LOCALAPPDATA%\peerparty\invite-templates`) with the lobby id as a placeholder, and
//! from then on PeerParty's own invites and Join requests send it with the current
//! lobby's id. Until the game has sent one, the overlay says so.
//!
//! Invites that arrive are accepted at once only when the player turned that on
//! (`PEERPARTY_INVITES=auto`, or the setting; see settings.rs). Otherwise each front end
//! tells the game one arrived, where its SDK has such an event, and the invite waits here
//! until the player accepts or declines it in the overlay. Accepting delivers it again,
//! and the front ends then send the SDK's "accepted" event (`decision` says which).

pub(crate) mod typing;

use peerparty_core::sync::traced::Mutex;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{Event, Lobby, PeerId};
use peerparty_protocol::ipc::{InviteBlock, Notice};

use crate::log;
use crate::net::{self, Front};

pub use peerparty_protocol::ipc::{
    INVITE_ACK_EVENT as EVENT_ACK, INVITE_EVENT as EVENT_NAME, INVITE_LAST_EVENT as EVENT_LAST,
};
/// Four bytes shared by every hooked game: the process id of the one last in front.
const FRONT_MAP: &str = "Local\\peerparty.front";

mod triggers;
use triggers::beep;
pub use triggers::start;

/// An SDK whose lobbies and presence carry invites (the table: hub/mod.rs `INVITES`,
/// in the order their presence is offered).
pub struct InviteCarrier {
    pub front: Front,
    /// The LAN namespaces its lobbies are kept under.
    pub namespaces: &'static [&'static str],
    /// The lobby the game is in through this SDK, by the SDK's own account of it.
    pub current_lobby: fn() -> Option<Lobby>,
    /// Where a friend joining us through this SDK's presence should go.
    pub my_connect: fn() -> Option<String>,
    /// Whether `peer` plays with us in a session whose lobbies don't say so.
    pub in_our_session: fn(PeerId) -> bool,
    /// How strongly this SDK claims an invite that arrived, by its connect string and
    /// its lobby's namespace (`taker` picks one SDK).
    pub accept_invite: fn(&str, Option<&str>) -> Claim,
    /// The join requests its SDK sends as invites (EOS's custom invites), if it has any.
    pub join_requests: Option<JoinRequests>,
    /// Why the game may have nothing to invite to, for the log (when the game uses it).
    pub diagnosis: fn() -> Option<String>,
}

/// An SDK's "please let me join you", which travels as an invite.
pub struct JoinRequests {
    /// Whether a connect string is a request to join us.
    pub is_request: fn(&str) -> bool,
    /// Whether it's the answer to our own request: a reply, nothing to answer.
    pub is_reply: fn(&str) -> bool,
    /// The player said no to `from`'s request.
    pub decline: fn(PeerId),
}

/// The carrier whose join request `connect` is.
fn join_request(connect: &str) -> Option<&'static JoinRequests> {
    carriers()
        .iter()
        .filter_map(|c| c.join_requests.as_ref())
        .find(|j| (j.is_request)(connect))
}

/// Whether `connect` is a reply to a join request of ours (it waits for no answer).
fn is_reply(connect: &str) -> bool {
    carriers()
        .iter()
        .filter_map(|c| c.join_requests.as_ref())
        .any(|j| (j.is_reply)(connect))
}

/// How strongly a carrier claims an invite, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Claim {
    No,
    /// It can take it when no one else will.
    Fallback,
    /// It takes it (the first such carrier in the table wins).
    Takes,
    /// It's this SDK's alone, when the game uses that SDK.
    SoleWhenUsed,
    /// It's this SDK's alone, whatever the game uses (no other SDK can read it).
    Sole,
}

fn carriers() -> &'static [&'static InviteCarrier] {
    crate::hub::INVITES
}

/// The front end that accepts an invite: one only, or the game would join twice. The
/// strongest claim among the SDKs the game uses (`fronts`) wins, the first in the table
/// on a tie; a `Sole` claim wins whether or not the game uses that SDK.
pub fn taker(connect: &str, ns: Option<&str>, fronts: &[Front]) -> Option<Front> {
    let mut best: Option<(Claim, Front)> = None;
    for c in carriers() {
        let claim = (c.accept_invite)(connect, ns);
        if claim == Claim::No || (claim != Claim::Sole && !fronts.contains(&c.front)) {
            continue;
        }
        if best.is_none_or(|(b, _)| claim > b) {
            best = Some((claim, c.front));
        }
    }
    best.map(|(_, f)| f)
}

/// The lobbies the carriers keep on the LAN that we're in.
pub fn my_carrier_lobbies(lan: &peerparty_core::Lan) -> Vec<Lobby> {
    carriers()
        .iter()
        .flat_map(|c| c.namespaces.iter())
        .flat_map(|ns| lan.my_lobbies(ns))
        .collect()
}

/// Whether `connect` is where one of the carriers' presence already points.
pub fn is_my_connect(connect: &str) -> bool {
    !connect.is_empty()
        && carriers()
            .iter()
            .any(|c| (c.my_connect)().is_some_and(|m| m == connect))
}

/// Where a friend joining us through `front`'s presence should go (empty: nowhere).
pub fn connect_of(front: Front) -> String {
    carriers()
        .iter()
        .find(|c| c.front == front)
        .and_then(|c| (c.my_connect)())
        .unwrap_or_default()
}

/// The lobby we're in, by an SDK's own account of it (EOS's, Steam's).
fn here() -> Option<Lobby> {
    carriers().iter().find_map(|c| (c.current_lobby)())
}

/// Sends an invite with an explicit connect string (the game's own invite button).
/// The lobby we're in rides along. Returns how many peers it reached.
pub fn send(to: Option<PeerId>, connect: &str) -> usize {
    learn(connect);
    deliver(to, connect, here())
}

// ---- invites learned from the game ----

/// Where the lobby id goes in a learned invite.
const LOBBY_MARK: &str = "{peerparty:lobby}";

/// Cached load state of this game's learned invite template (read once from disk).
enum LearnState {
    Unprobed,
    None,
    Learned(String),
}

fn learned_path() -> Option<std::path::PathBuf> {
    let name = crate::util::local_store::file_name(&net::game_key())?;
    Some(crate::util::local_store::sdk_dir("invite-templates")?.join(format!("{name}.txt")))
}

fn learned() -> Option<String> {
    let mut l = crate::sys::lock(&STATE.learned);
    if matches!(*l, LearnState::Unprobed) {
        let loaded = learned_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| t.trim().to_string())
            .filter(|t| t.contains(LOBBY_MARK));
        *l = match loaded {
            Some(t) => LearnState::Learned(t),
            None => LearnState::None,
        };
    }
    match &*l {
        LearnState::Learned(t) => Some(t.clone()),
        LearnState::Unprobed | LearnState::None => None,
    }
}

/// The template of an invite that names `lobby_id`: the id swapped for the mark.
fn template_of(connect: &str, lobby_id: &str) -> Option<String> {
    let c = connect.trim();
    if c.is_empty()
        || lobby_id.len() < 4
        || c.starts_with(CODE_PREFIX)
        || c == JOIN_REQUEST
        || !c.contains(lobby_id)
    {
        return None;
    }
    Some(c.replace(lobby_id, LOBBY_MARK))
}

/// A learned invite for the lobby `lobby_id`.
fn fill(template: &str, lobby_id: &str) -> String {
    template.replace(LOBBY_MARK, lobby_id)
}

/// Keeps the game's own invite as this game's template when it names the lobby we're in.
fn learn(connect: &str) {
    let Some(lobby) = current_lobby() else { return };
    let Some(t) = template_of(connect, &lobby.id) else {
        return;
    };
    if learned().as_deref() == Some(t.as_str()) {
        return;
    }
    let saved = learned_path().is_some_and(|p| {
        p.parent()
            .is_some_and(|d| std::fs::create_dir_all(d).is_ok())
            && crate::saves::write_whole(&p, t.as_bytes()).is_ok()
    });
    *crate::sys::lock(&STATE.learned) = LearnState::Learned(t);
    log!(
        "invite: learned this game's invite from its own (the lobby id in it){}; peerparty's Invite and Join use it from now on",
        if saved {
            ", kept for next time"
        } else {
            ", for this run only (couldn't save it)"
        }
    );
}

/// The game's own invite, learned earlier, for the lobby we're in now.
fn learned_connect() -> Option<String> {
    let t = learned()?;
    Some(fill(&t, &current_lobby()?.id))
}

/// Invites to a Steam lobby (the game's "invite to lobby"), with our `connect` presence
/// for games that join through that instead.
pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
    deliver(to, &real_connect().unwrap_or_default(), Some(lobby))
}

/// Where a friend joining us through an SDK's presence or learned invite should go
/// (never a Photon room code).
fn real_connect() -> Option<String> {
    if let Some(c) = carriers()
        .iter()
        .find_map(|c| (c.my_connect)().filter(|c| !c.is_empty()))
    {
        return Some(c);
    }
    learned_connect()
}

/// Picks what `connect` string an invite carries: a real SDK connect string first; when
/// we're in an invite-carrier lobby (`has_lobby`) leave it empty so the real lobby
/// invite goes through; only fall back to a Photon room code when no carrier lobby or
/// connect string exists.
fn pick_connect(real: Option<String>, has_lobby: bool, room_code: Option<String>) -> String {
    if let Some(c) = real.filter(|c| !c.is_empty()) {
        return c;
    }
    if has_lobby {
        return String::new();
    }
    room_code
        .map(|code| format!("{CODE_PREFIX}{code}"))
        .unwrap_or_default()
}

/// Where a friend joining us should go: the first carrier's presence (Steam's `connect`,
/// EOS's join info, PlayFab, Galaxy) or a learned invite; otherwise, when we aren't in
/// any carrier's lobby, the Photon room code to type.
fn my_connect() -> String {
    let real = real_connect();
    let has_lobby = here().is_some();
    let room = if real.is_none() && !has_lobby {
        crate::photon::room_view().map(|r| r.code)
    } else {
        None
    };
    pick_connect(real, has_lobby, room)
}

/// What an invite to a game that joins by room code (Photon) carries: the code, for the
/// other player to type into their game (the overlay does it for them).
pub const CODE_PREFIX: &str = "peerparty:code:";

/// The Photon room we're in, as a lobby for the overlay (its code is the lobby's id).
fn room_lobby() -> Option<Lobby> {
    let r = crate::photon::room_view()?;
    let mut l = Lobby::new("photon.room");
    l.id = r.code;
    l.owner = r.host;
    l.max_members = r.max;
    l.members = r
        .members
        .into_iter()
        .map(|id| peerparty_core::Member {
            id,
            attrs: Vec::new(),
        })
        .collect();
    Some(l)
}

/// The lobby we're in, through any SDK, for the overlay. Never starts the LAN (the
/// overlay asks from every process it talks to, a game's starter program too).
pub fn current_lobby() -> Option<Lobby> {
    let lan = net::lan_if_started()?;
    if let Some(l) = here() {
        return Some(l);
    }
    carriers()
        .iter()
        .flat_map(|c| c.namespaces.iter())
        .chain(crate::hub::OTHER_LOBBIES)
        .find_map(|ns| lan.my_lobbies(ns).into_iter().next())
        .or_else(room_lobby)
}

/// The connect string of a "please invite me" message (the overlay's Join button). A
/// copy that gets one invites the sender to where it is.
pub const JOIN_REQUEST: &str = "peerparty:join-request";

/// Players we asked to invite us, and when: their invite is accepted without asking.
const JOIN_WAIT: Duration = Duration::from_secs(20);

/// The answers to a Join request that sends no invite, back to the player who asked:
/// they're with us already, or we aren't anywhere to invite them to.
pub const JOIN_TOGETHER: &str = "peerparty:join-together";
pub const JOIN_NOWHERE: &str = "peerparty:join-nowhere";
/// The first PeerParty that understands them.
const ANSWERS_SINCE: (u32, u32, u32) = (0, 4, 7);

/// Whether `peer` plays with us in a session whose lobbies don't say so (a carrier's
/// `in_our_session`, as Demonware's over Steam): such a game makes a fresh lobby for
/// each player who joins.
pub fn in_our_session(peer: PeerId) -> bool {
    carriers().iter().any(|c| (c.in_our_session)(peer))
}

/// Whether `peer` is with us already: in the lobby we're in, through any SDK, or in our
/// game's session.
fn with_us(peer: PeerId) -> bool {
    in_our_session(peer)
        || here()
            .or_else(current_lobby)
            .is_some_and(|l| l.member(peer).is_some())
}

/// A peer's name for the overlay's notes.
fn name_of(peer: PeerId) -> String {
    net::lan_if_started()
        .and_then(|l| l.peer_name(peer))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "That player".into())
}

/// The overlay's Join button: asks `peer` to invite us to where it is. A player we're
/// with already is told so instead of asked.
pub fn request_join(peer: PeerId) {
    let Some(lan) = net::lan() else { return };
    if with_us(peer) {
        log!("join: {peer} is with us already; not asking for an invite");
        join_answered(peer, JOIN_TOGETHER);
        beep(false);
        return;
    }
    {
        let mut j = crate::sys::lock(&STATE.joining);
        j.retain(|(p, t)| *p != peer && t.elapsed() < JOIN_WAIT);
        j.push((peer, Instant::now()));
    }
    let n = lan.invite(Some(peer), JOIN_REQUEST, None);
    log!(
        "join: asked {peer} to invite us ({})",
        if n > 0 { "sent" } else { "not reachable" }
    );
}

/// Maximum concurrent background workers answering incoming `JOIN_REQUEST` messages.
const JOIN_WORKERS_MAX: usize = 4;

struct JoinWorkerGuard;

impl Drop for JoinWorkerGuard {
    fn drop(&mut self) {
        STATE.join_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A player asked us to invite them (net.rs, instead of passing it to the game).
pub fn join_requested(from: PeerId) {
    if STATE
        .join_workers
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < JOIN_WORKERS_MAX).then_some(n + 1)
        })
        .is_err()
    {
        log!("join: too many concurrent join requests; ignoring {from}");
        return;
    }
    log!("join: {from} asked to be invited");
    // Off the game's tick: inviting reads the front ends' lobbies under their locks.
    let guard = JoinWorkerGuard;
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-join".into())
        .spawn(move || {
            let _guard = guard;
            let connect = my_connect();
            let lobby = here();
            // Older copies would show the answer as an invite to nowhere.
            let answer = |what: &str| {
                if let Some(lan) = net::lan_if_started()
                    && net::peer_at_least(lan, from, ANSWERS_SINCE)
                {
                    lan.invite(Some(from), what, None);
                }
            };
            if with_us(from) {
                log!(
                    "join: {from} is with us already (our lobby or our game's session); telling them so"
                );
                answer(JOIN_TOGETHER);
                return;
            }
            if connect.is_empty() && lobby.is_none() {
                let why = why_not_with(&net::fronts());
                log!("join: nothing to invite {from} to yet: {}", why.english());
                crate::ipc::note_notice(Notice::join_asked(why));
                answer(JOIN_NOWHERE);
                return;
            }
            deliver(Some(from), &connect, lobby);
        })
    {
        log!("join: failed to spawn worker for {from}: {err}");
    }
}

/// A player we asked to invite us answered without an invite (`JOIN_TOGETHER` or
/// `JOIN_NOWHERE`): the overlay says why nothing came.
pub fn join_answered(from: PeerId, what: &str) {
    crate::sys::lock(&STATE.joining).retain(|(p, _)| *p != from);
    let name = name_of(from);
    if what == JOIN_TOGETHER {
        log!("join: {from} says we're with them already");
        crate::ipc::note_notice(Notice::already_together(&name));
    } else {
        log!("join: {from} isn't anywhere we can join yet");
        crate::ipc::note_notice(Notice::cant_join(&name));
    }
}

/// Whether we asked this player to invite us a moment ago (peeks; `decision` takes it).
fn joining(from: PeerId) -> bool {
    crate::sys::lock(&STATE.joining)
        .iter()
        .any(|(p, t)| *p == from && t.elapsed() < JOIN_WAIT)
}

/// Whether there's anywhere to invite to yet (never starts the LAN; see current_lobby).
pub fn can_invite() -> bool {
    net::lan_if_started().is_some() && (!my_connect().is_empty() || here().is_some())
}

/// Why nothing can be invited to, for the overlay; None when inviting works now.
pub fn why_not() -> Option<InviteBlock> {
    if can_invite() {
        return None;
    }
    if net::official_servers() {
        return Some(InviteBlock::OfficialServers);
    }
    let fronts = net::fronts();
    Some(why_not_with(&fronts))
}

/// `why_not` for these active front ends: a game whose only online services are ones
/// PeerParty can't hand an invite to (Xbox's invites and PlayFab Party only, say) is
/// told so, instead of being asked to host first.
fn why_not_with(fronts: &[net::Front]) -> InviteBlock {
    why_not_for(
        fronts,
        &crate::config::modes::official_in_use(),
        &net::services_off(),
        crate::photon::local_room(),
        current_lobby().is_some(),
    )
}

/// `why_not_with`, given the services left on their official servers this run: a game
/// that hosts its rooms there (Photon's cloud, say) has nothing PeerParty can invite to,
/// however many rooms it made, so it's told to use the game's own codes. A game hosting
/// a Photon room on PeerParty's own servers (`photon_room`) is hosting: Photon has no
/// invites, so it's told how the others join it instead of to host first. A game whose
/// services were turned off for it (`off`, PEERPARTY_SKIP) and that plays through none
/// PeerParty answers is told which, not to host first: its lobbies never reach
/// PeerParty. A game in a lobby PeerParty knows (`in_lobby`) but with no way to hand it
/// over is told how PeerParty learns one (`LearnFirst`). The layers that count as off
/// are the ones lobbies travel through (catalog.rs `carries_lobbies`: voice and sign-in
/// layers don't), and the front ends that carry an invite are the catalog's too
/// (`Front::carries_invites`).
fn why_not_for(
    fronts: &[net::Front],
    official: &[&str],
    off: &[&str],
    photon_room: Option<String>,
    in_lobby: bool,
) -> InviteBlock {
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    if !official.is_empty() {
        return InviteBlock::Official(names(official));
    }
    if let Some(room) = photon_room {
        return InviteBlock::PhotonRoom(room);
    }
    let carried = fronts.iter().any(|f| f.carries_invites());
    let off: Vec<&str> = off
        .iter()
        .copied()
        .filter(|l| peerparty_protocol::catalog::carries_lobbies(l))
        .collect();
    if !off.is_empty() && !carried {
        return InviteBlock::LayersOff(names(&off));
    }
    if !fronts.is_empty() && !carried {
        let labels: Vec<&str> = fronts.iter().map(|f| f.label()).collect();
        return InviteBlock::Unsupported(names(&labels));
    }
    if in_lobby {
        return InviteBlock::LearnFirst;
    }
    InviteBlock::HostFirst
}

/// Invites everyone on this network to wherever we are: our presence `connect` and/or
/// lobby. Room and public players are only ever invited one at a time, by name.
pub fn everyone() -> usize {
    to(None)
}

/// Invites one player (or everyone) to wherever we are, with a chime: an error chime
/// when we aren't anywhere yet.
pub fn to(target: Option<PeerId>) -> usize {
    let (connect, lobby) =
        crate::overlay::dialog_target().unwrap_or_else(|| (my_connect(), here()));
    if connect.is_empty() && lobby.is_none() {
        let fronts = net::fronts();
        let why = why_not_with(&fronts);
        log!("invite: nothing to invite to: {}", why.english());
        for d in carriers()
            .iter()
            .filter(|c| fronts.contains(&c.front))
            .filter_map(|c| (c.diagnosis)())
        {
            log!("invite: {d}");
        }
        crate::ipc::note_notice(Notice::cant_invite(why));
        beep(false);
        return 0;
    }
    let reached = deliver_to(target, &connect, lobby);
    let n = reached.len();
    if n > 0 {
        let names: Vec<String> = reached.iter().map(|p| name_of(*p)).collect();
        crate::ipc::note_notice(Notice::invite_sent(&names));
    } else {
        crate::ipc::note_notice(Notice::nobody_to_invite());
    }
    beep(n > 0);
    n
}

/// Invites each target that isn't already in the lobby. A game asked to join the
/// lobby it's in may leave and rejoin it, which drops a connection
/// that was working. Everyone (`to` None) means the players on this network only: a
/// room's friends and public players get an invite only when picked by name.
fn deliver(to: Option<PeerId>, connect: &str, lobby: Option<Lobby>) -> usize {
    deliver_to(to, connect, lobby).len()
}

/// `deliver`, saying who it reached.
fn deliver_to(to: Option<PeerId>, connect: &str, lobby: Option<Lobby>) -> Vec<PeerId> {
    let Some(lan) = net::lan() else {
        return Vec::new();
    };
    let inside = if lobby.is_none() {
        current_lobby()
    } else {
        None
    };
    let targets: Vec<PeerId> = lan
        .peers()
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| match to {
            Some(t) => t == *p,
            None => {
                !net::has_live_host(*p)
                    && !matches!(
                        lan.peer_trust(*p),
                        Some(peerparty_core::Trust::Room | peerparty_core::Trust::Public)
                    )
            }
        })
        // Whoever is in the lobby we're in, through any SDK, is there already.
        .filter(|p| {
            lobby
                .as_ref()
                .or(inside.as_ref())
                .is_none_or(|l| l.member(*p).is_none())
        })
        .filter(|p| {
            !connect.starts_with(CODE_PREFIX) || room_lobby().is_none_or(|r| r.member(*p).is_none())
        })
        .collect();
    let reached: Vec<PeerId> = targets
        .into_iter()
        .filter(|p| lan.invite(Some(*p), connect, lobby.as_ref()) > 0)
        .collect();
    log!(
        "invite sent to {} player(s) not already in the lobby: connect={connect:?} lobby={:?}",
        reached.len(),
        lobby.as_ref().map(|l| l.id.as_str())
    );
    reached
}

// ---- invites that arrive ----

/// How a front end handles an invite it is delivering to the game.
pub use peerparty_hook_rt::host::InviteDecision as Decision;

/// An invite waiting for the player.
#[derive(Clone, Debug)]
pub struct Pending {
    pub id: u64,
    pub from: PeerId,
    pub connect: String,
    pub lobby: Option<Lobby>,
    pub at: Instant,
}

impl Pending {
    /// What the overlay says about it, after the sender's name.
    pub fn kind(&self) -> &'static str {
        if self.connect.starts_with(CODE_PREFIX) {
            "sent you a room code"
        } else if join_request(&self.connect).is_some() {
            "asks to join you"
        } else {
            "invited you"
        }
    }
}

type Key = (PeerId, String, Option<String>);

struct ForcedEntry {
    key: Key,
    pushed: Instant,
    told: Option<Instant>,
}

/// Consolidated runtime state for invite routing, join-request tracking, and pending queue.
///
/// Lock discipline: `learned` (`invite.learned`), `joining` (`invite.joining`), `pending`
/// (`invite.pending`), and `forced` (`invite.forced`) are independent leaf mutexes; never
/// hold more than one at a time, and release before sending over LAN or invoking carriers.
struct InviteState {
    /// This game's learned invite template, read once.
    learned: Mutex<LearnState>,
    joining: Mutex<Vec<(PeerId, Instant)>>,
    pending: Mutex<Vec<Pending>>,
    /// Invites the player accepted, and when a front end was first told so. A game often
    /// runs two SDKs' front ends, each handed the same invite and each asking `decision`:
    /// all of them hear "accepted" for `FORCED_FOR` from the first, not only whichever
    /// asked first. Unconsumed entries expire after `FORCED_PENDING_FOR`.
    forced: Mutex<Vec<ForcedEntry>>,
    join_workers: AtomicUsize,
    next_id: AtomicU64,
    /// Bumped whenever the pending list changes, so ipc.rs knows to send it.
    changes: AtomicU64,
    start: Once,
}

impl InviteState {
    const fn new() -> Self {
        Self {
            learned: Mutex::new("invite.learned", LearnState::Unprobed),
            joining: Mutex::new("invite.joining", Vec::new()),
            pending: Mutex::new("invite.pending", Vec::new()),
            forced: Mutex::new("invite.forced", Vec::new()),
            join_workers: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
            changes: AtomicU64::new(0),
            start: Once::new(),
        }
    }
}

static STATE: InviteState = InviteState::new();
const FORCED_FOR: Duration = Duration::from_secs(2);
const FORCED_PENDING_FOR: Duration = Duration::from_secs(30);

fn prune_forced(forced: &mut Vec<ForcedEntry>) {
    forced.retain(|e| match e.told {
        Some(t) => t.elapsed() < FORCED_FOR,
        None => e.pushed.elapsed() < FORCED_PENDING_FOR,
    });
    if forced.len() > PENDING_MAX {
        let drop_n = forced.len() - PENDING_MAX;
        forced.drain(..drop_n);
    }
}

/// Unanswered invites are dropped after this long.
const PENDING_FOR: Duration = Duration::from_secs(600);
/// Invites waiting at most, from one player and in all: a new one takes the place of
/// that player's oldest (or the oldest of all). Nobody sorts through more than a few,
/// and each is a row in the overlay and in every state update sent to it.
const PENDING_PER_PLAYER: usize = 3;
const PENDING_MAX: usize = 32;

/// Adds an invite to the waiting ones, within the limits.
fn push_pending(p: &mut Vec<Pending>, new: Pending) {
    while p.iter().filter(|x| x.from == new.from).count() >= PENDING_PER_PLAYER {
        let Some(i) = p.iter().position(|x| x.from == new.from) else {
            break;
        };
        p.remove(i);
    }
    while p.len() >= PENDING_MAX {
        p.remove(0);
    }
    p.push(new);
}

fn key(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Key {
    (from, connect.to_string(), lobby.map(|l| l.id.clone()))
}

/// What to do with this invite (front ends call it once per delivery).
pub fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
    let k = key(from, connect, lobby);
    let was_joining = {
        let mut j = crate::sys::lock(&STATE.joining);
        if let Some(i) = j
            .iter()
            .position(|(p, t)| *p == from && t.elapsed() < JOIN_WAIT)
        {
            j.remove(i);
            true
        } else {
            false
        }
    };
    if was_joining {
        log!("join: {from} invited us as asked; accepted");
        let now = Instant::now();
        let mut forced = crate::sys::lock(&STATE.forced);
        prune_forced(&mut forced);
        forced.push(ForcedEntry {
            key: k,
            pushed: now,
            told: Some(now),
        });
        return Decision::Forced;
    }
    {
        let mut forced = crate::sys::lock(&STATE.forced);
        prune_forced(&mut forced);
        if let Some(entry) = forced.iter_mut().find(|e| e.key == k) {
            entry.told.get_or_insert_with(Instant::now);
            return Decision::Forced;
        }
    }
    if auto_for(from) {
        Decision::Auto
    } else {
        Decision::Ask
    }
}

/// Invites accepted without asking: when the player said so, or when there's no
/// overlay to ask in, and never from a public player (a stranger), whose invites
/// always wait for the player.
fn auto_for(from: PeerId) -> bool {
    let trust = crate::net::lan_if_started().and_then(|l| l.peer_trust(from));
    auto_rule(crate::config::settings::auto_accept(), overlay_on(), trust)
}

/// `auto_for` from what it depends on. With the overlay off (the game started without
/// the launcher's pipe) an invite that waited would wait until it expired, since
/// nothing can show it: LAN and room players' invites go through as if auto-accept
/// were on. A stranger's still wait, and so go nowhere, which is the safe side.
fn auto_rule(auto_accept: bool, overlay: bool, trust: Option<peerparty_core::Trust>) -> bool {
    trust != Some(peerparty_core::Trust::Public) && (auto_accept || !overlay)
}

/// Whether the overlay can show waiting invites. Tests run without the launcher's pipe
/// and test the waiting itself, so they count as having one.
fn overlay_on() -> bool {
    cfg!(test) || crate::ipc::enabled()
}

/// A fresh invite from the LAN (net.rs, before it reaches the front ends). Unless
/// invites are accepted at once, it waits for the player.
pub fn arrived(ev: &Event) {
    let Event::Invite {
        from,
        connect,
        lobby,
    } = ev
    else {
        return;
    };
    if auto_for(*from) || is_reply(connect) || joining(*from) {
        return;
    }
    let mut p = crate::sys::lock(&STATE.pending);
    p.retain(|x| x.code().is_some() || x.at.elapsed() < PENDING_FOR);
    let k = key(*from, connect, lobby.as_ref());
    p.retain(|x| key(x.from, &x.connect, x.lobby.as_ref()) != k);
    let id = STATE.next_id.fetch_add(1, Ordering::Relaxed);
    log!("invite {id} from {from} waits for the player (auto-accept is off)");
    push_pending(
        &mut p,
        Pending {
            id,
            from: *from,
            connect: connect.clone(),
            lobby: lobby.clone(),
            at: Instant::now(),
        },
    );
    STATE.changes.fetch_add(1, Ordering::Relaxed);
}

impl Pending {
    /// The room code this carries, for an invite to a game that joins by code.
    pub fn code(&self) -> Option<&str> {
        self.connect.strip_prefix(CODE_PREFIX)
    }
}

/// A room code from another player (net.rs, instead of passing it to the game): it
/// stays in the overlay (overwriting any earlier room code) until replaced by a new one
/// or dismissed.
pub fn code_arrived(from: PeerId, code: &str) {
    let Some(code) = crate::invite::typing::clean_code(code) else {
        return;
    };
    let connect = format!("{CODE_PREFIX}{code}");
    let mut p = crate::sys::lock(&STATE.pending);
    p.retain(|x| x.code().is_none() && x.at.elapsed() < PENDING_FOR);
    let id = STATE.next_id.fetch_add(1, Ordering::Relaxed);
    log!("room code {code} from {from} waits for the player (pending {id})");
    push_pending(
        &mut p,
        Pending {
            id,
            from,
            connect,
            lobby: None,
            at: Instant::now(),
        },
    );
    STATE.changes.fetch_add(1, Ordering::Relaxed);
}

/// The overlay's "type what's on the clipboard": a code copied from a chat, say.
pub fn type_clipboard() {
    match crate::invite::typing::clipboard_text()
        .and_then(|t| crate::invite::typing::clean_code(&t))
    {
        Some(code) => crate::invite::typing::type_code(code),
        None => {
            log!("type: nothing on the clipboard that looks like a room code");
            crate::ipc::note_notice(Notice::no_code_to_paste());
        }
    }
}

/// Invites waiting for the player, oldest first.
pub fn pending() -> Vec<Pending> {
    let mut p = crate::sys::lock(&STATE.pending);
    p.retain(|x| x.code().is_some() || x.at.elapsed() < PENDING_FOR);
    p.clone()
}

fn take_pending(id: u64) -> Option<Pending> {
    let mut p = crate::sys::lock(&STATE.pending);
    let i = p.iter().position(|x| x.id == id)?;
    STATE.changes.fetch_add(1, Ordering::Relaxed);
    Some(p.remove(i))
}

/// Looks up pending invite `id` for acceptance: a room code stays in `PENDING` (so the
/// player can type it again if it missed the input box), while any other invite is
/// removed.
#[expect(
    clippy::large_enum_variant,
    reason = "short-lived return value from accept_pending"
)]
enum Accepted {
    Code { from: PeerId, code: String },
    Invite(Pending),
}

fn accept_pending(id: u64) -> Option<Accepted> {
    let mut p = crate::sys::lock(&STATE.pending);
    let i = p.iter().position(|x| x.id == id)?;
    if let Some(code) = p[i].code().map(str::to_string) {
        p[i].at = Instant::now();
        return Some(Accepted::Code {
            from: p[i].from,
            code,
        });
    }
    STATE.changes.fetch_add(1, Ordering::Relaxed);
    Some(Accepted::Invite(p.remove(i)))
}

/// The player accepted an invite in the overlay: a room code is typed into the game
/// while staying available until overwritten or dismissed; anything else goes to the
/// front ends again and this time they accept it.
pub fn accept(id: u64) -> bool {
    match accept_pending(id) {
        None => false,
        Some(Accepted::Code { from, code }) => {
            log!("room code {code} from {from} accepted by the player: typing it into the game");
            crate::invite::typing::type_code(code);
            true
        }
        Some(Accepted::Invite(inv)) => {
            log!("invite {id} from {} accepted by the player", inv.from);
            {
                let mut forced = crate::sys::lock(&STATE.forced);
                prune_forced(&mut forced);
                forced.push(ForcedEntry {
                    key: key(inv.from, &inv.connect, inv.lobby.as_ref()),
                    pushed: Instant::now(),
                    told: None,
                });
            }
            net::redeliver(Event::Invite {
                from: inv.from,
                connect: inv.connect,
                lobby: inv.lobby,
            });
            true
        }
    }
}

/// The player declined: a request to join hears no, anything else is just dropped.
pub fn decline(id: u64) -> bool {
    let Some(inv) = take_pending(id) else {
        return false;
    };
    log!("invite {id} from {} declined by the player", inv.from);
    if let Some(j) = join_request(&inv.connect) {
        (j.decline)(inv.from);
    }
    true
}

#[cfg(test)]
mod tests;
