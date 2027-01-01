//! PeerParty's PlayFab Party layer (on in every game started through PeerParty): the game's Party networks run
//! between copies of the game on the LAN instead of through Azure relays.
//!
//! Every `Party*` export of the game's Party DLL is swapped by name (`hook_rt::swap`); the real
//! library is never initialized. A Party network is a LAN lobby (namespace
//! `party.network`, id = the network's GUID) and its network descriptor serializes to
//! `PP1-<guid>`. Each member's endpoint is a member attribute (its entity id), and
//! endpoint messages travel on the LAN channel `party:<guid>`. State changes queue up
//! and reach the game through `PartyStartProcessingStateChanges`, in the order the
//! Party SDK documents (connect, authenticate, endpoint created...).
//!
//! Who may use a network is the network owner's copy's call (party/auth.rs): a joiner's
//! user is shown to the others once the owner has checked its invitation.
//!
//! Chat controls, text chat and voice chat are carried too (party/chat.rs): a chat
//! control the game connects to a network is a member attribute like an endpoint,
//! and its voice and text ride `hook_voice`'s room `party:<guid>`. Transcription and
//! text-to-speech report unsupported. A game that never makes a chat control sees
//! exactly what it saw before chat existed here. Struct layouts follow Party.h as
//! mirrored by PlayFab's open-source Unity plugin (github.com/PlayFab/PlayFabPartyUnity,
//! PartyCSharpSDK.Interop) and Party_c.h from the C++ SDK
//! (nuget.org/packages/Microsoft.PlayFab.PlayFabParty.Cpp.Windows).

mod auth;
mod chat;
mod endpoints;
mod exports;
mod state;
#[cfg(test)]
mod tests;
pub mod xbl;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CString, c_char};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, Member, MemberStatus, Packet, PeerId, SendResult, Value,
    find_attr, set_attr,
};

use crate::log;
use crate::net::{self, Front};
use crate::sys::pe::Export;

use exports::{note, resolve};

/// Lobby namespace used for PlayFab Party networks.
pub const NS: &str = "party.network";
const SOCKET_PREFIX: &str = "party:";
const DESCRIPTOR_PREFIX: &str = "PP1-";
const REGION: &str = "LAN";
const ENTITY_KEY: &str = "ep";
/// The member attribute with the unique identifier our endpoint took in the network
/// (`choose_uid`): every PC shows that one, so two players never share one.
const UID_KEY: &str = "uid";

const OK: u32 = 0;
/// PeerParty's "not supported here" (chat, kicking, unknown functions).
const E_UNSUPPORTED: u32 = 1;
const E_BAD_HANDLE: u32 = 2;
const E_BAD_ARG: u32 = 3;
/// An audio source stream has no buffer ready.
const E_NO_BUFFER: u32 = 5;
/// Party's own "network no longer exists".
const E_NETWORK_GONE: u32 = 4104;

// PARTY_STATE_CHANGE_TYPE
const REGIONS_CHANGED: u32 = 0;
const DESTROY_LOCAL_USER_COMPLETED: u32 = 1;
const CREATE_NEW_NETWORK_COMPLETED: u32 = 2;
const CONNECT_TO_NETWORK_COMPLETED: u32 = 3;
const AUTHENTICATE_LOCAL_USER_COMPLETED: u32 = 4;
const NETWORK_CONFIGURATION_MADE_AVAILABLE: u32 = 5;
const LOCAL_USER_REMOVED: u32 = 7;
const REMOVE_LOCAL_USER_COMPLETED: u32 = 8;
const CREATE_ENDPOINT_COMPLETED: u32 = 10;
const DESTROY_ENDPOINT_COMPLETED: u32 = 11;
const ENDPOINT_CREATED: u32 = 12;
const ENDPOINT_DESTROYED: u32 = 13;
const REMOTE_DEVICE_CREATED: u32 = 14;
const REMOTE_DEVICE_DESTROYED: u32 = 15;
const REMOTE_DEVICE_JOINED_NETWORK: u32 = 16;
const REMOTE_DEVICE_LEFT_NETWORK: u32 = 17;
const LEAVE_NETWORK_COMPLETED: u32 = 19;
const NETWORK_DESTROYED: u32 = 20;
const ENDPOINT_MESSAGE_RECEIVED: u32 = 21;
const DATA_BUFFERS_RETURNED: u32 = 22;
const CREATE_INVITATION_COMPLETED: u32 = 51;
const REVOKE_INVITATION_COMPLETED: u32 = 52;
const INVITATION_CREATED: u32 = 53;
const INVITATION_DESTROYED: u32 = 54;

// PARTY_STATE_CHANGE_RESULT
const SUCCEEDED: u32 = 0;
const CANCELED_BY_TITLE: u32 = 2;
const NETWORK_NO_LONGER_EXISTS: u32 = 11;
const NETWORK_NOT_JOINABLE: u32 = 12;
const LEAVE_NETWORK_CALLED: u32 = 14;

// PARTY_DESTROYED_REASON
const REASON_REQUESTED: u32 = 0;
const REASON_DISCONNECTED: u32 = 1;
const REASON_KICKED: u32 = 2;
const REASON_CREATION_FAILED: u32 = 4;

const SEND_GUARANTEED: u32 = 1;
const SEND_SEQUENTIAL: u32 = 2;
/// PARTY_SEND_MESSAGE_OPTIONS_DONT_COPY_DATA_BUFFERS: the game keeps its buffers until a
/// data-buffers-returned change. PeerParty copies them while sending, so it queues that
/// change as soon as the send is accepted.
const SEND_DONT_COPY: u32 = 4;
/// How long an endpoint message may wait for its sender's endpoint (or ours) to be shown.
const EARLY_WAIT: Duration = Duration::from_secs(5);
/// How long connecting to a network that's gone takes to fail. Party's service takes a
/// while to say so; meanwhile the game that left it sees us in its lobby and can make
/// a new one there. Failing at once, a game that leaves its lobby on the failure was
/// in and out before the other noticed, and tried the gone network again.
const GONE_WAIT: Duration = Duration::from_secs(5);
/// Most endpoint messages waiting that way at once.
const EARLY_MAX: usize = 4096;
/// Most batches of state changes the game may hold (started, not all returned) before
/// the oldest is let go.
const MAX_BATCHES: usize = 64;
/// How often the endpoint traffic summary is logged while messages flow.
const TRAFFIC_EVERY: Duration = Duration::from_secs(60);

const INVITATION_ID_BUFFER: usize = 128;

// ---- Party.h structs (pointers as usize so the state can move between threads) ----

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    id: [u8; 37],
    region: [u8; 20],
    opaque: [u8; 301],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NetConfig {
    max_users: u32,
    max_devices: u32,
    max_users_per_device: u32,
    max_devices_per_user: u32,
    max_endpoints_per_device: u32,
    direct_peer: u32,
}

#[repr(C)]
struct Region {
    name: [u8; 20],
    rtt_ms: u32,
}

#[repr(C)]
struct InvitationConfig {
    identifier: usize,
    revocability: u32,
    entity_count: u32,
    entity_ids: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DataBuffer {
    buffer: usize,
    len: u32,
}

#[repr(C)]
struct ResultOnly {
    ty: u32,
    result: u32,
    detail: u32,
}

#[repr(C)]
struct DestroyLocalUserCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    user: usize,
    async_id: usize,
}

#[repr(C)]
struct CreateNewNetworkCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    user: usize,
    config: NetConfig,
    region_count: u32,
    regions: usize,
    async_id: usize,
    descriptor: Descriptor,
    applied_invitation: usize,
}

#[repr(C)]
struct ConnectCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    descriptor: Descriptor,
    async_id: usize,
    network: usize,
}

#[repr(C)]
struct AuthenticateCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    network: usize,
    user: usize,
    invitation: usize,
    async_id: usize,
}

#[repr(C)]
struct ConfigMadeAvailable {
    ty: u32,
    network: usize,
    config: usize,
}

#[repr(C)]
struct LocalUserRemoved {
    ty: u32,
    network: usize,
    user: usize,
    reason: u32,
}

#[repr(C)]
struct RemoveLocalUserCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    network: usize,
    user: usize,
    async_id: usize,
}

#[repr(C)]
struct CreateEndpointCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    network: usize,
    user: usize,
    async_id: usize,
    endpoint: usize,
}

#[repr(C)]
struct DestroyEndpointCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    network: usize,
    endpoint: usize,
    async_id: usize,
}

#[repr(C)]
struct EndpointCreated {
    ty: u32,
    network: usize,
    endpoint: usize,
}

#[repr(C)]
struct EndpointDestroyed {
    ty: u32,
    network: usize,
    endpoint: usize,
    reason: u32,
    detail: u32,
}

#[repr(C)]
struct DeviceOnly {
    ty: u32,
    device: usize,
}

#[repr(C)]
struct DeviceJoined {
    ty: u32,
    device: usize,
    network: usize,
}

#[repr(C)]
struct DeviceLeft {
    ty: u32,
    reason: u32,
    detail: u32,
    device: usize,
    network: usize,
}

#[repr(C)]
struct LeaveCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    network: usize,
    async_id: usize,
}

#[repr(C)]
struct NetworkDestroyed {
    ty: u32,
    reason: u32,
    detail: u32,
    network: usize,
}

#[repr(C)]
struct MessageReceived {
    ty: u32,
    network: usize,
    sender: usize,
    receiver_count: u32,
    receivers: usize,
    options: u32,
    size: u32,
    buffer: usize,
}

#[repr(C)]
struct DataBuffersReturned {
    ty: u32,
    network: usize,
    sender: usize,
    buffer_count: u32,
    buffers: usize,
    message_id: usize,
}

#[repr(C)]
struct CreateInvitationCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    network: usize,
    user: usize,
    async_id: usize,
    invitation: usize,
}

#[repr(C)]
struct InvitationCreated {
    ty: u32,
    network: usize,
    invitation: usize,
}

#[repr(C)]
struct RevokeInvitationCompleted {
    ty: u32,
    result: u32,
    detail: u32,
    network: usize,
    user: usize,
    async_id: usize,
    invitation: usize,
}

#[repr(C)]
struct InvitationDestroyed {
    ty: u32,
    network: usize,
    invitation: usize,
    reason: u32,
    detail: u32,
}

// ---- PeerParty's objects ----

#[cfg(test)]
#[repr(C)]
struct PartyInitConfig {
    title_id: *const c_char,
    audio_task_queue: usize,
    networking_task_queue: usize,
}

struct User {
    entity: CString,
    entity_type: CString,
}

struct Device {
    peer: Option<PeerId>,
}

struct Endpoint {
    network: usize,
    peer: Option<PeerId>,
    entity: CString,
    uid: u16,
    device: usize,
    user: usize,
}

/// Whether our user is in `n`: authenticated, not waiting on the owner's verdict. Party
/// shows a device the network (its endpoint, the others') only from then on.
fn signed_in(n: &Network) -> bool {
    n.user != 0 && n.auth.is_none()
}

struct Invitation {
    network: usize,
    id: String,
    /// `config.identifier` points into it.
    _id: CString,
    /// Seen counting in the network's lobby (auth.rs), so a later absence means it went.
    seen: bool,
    creator: CString,
    config: Box<InvitationConfig>,
    /// The entity ids `config` points at, and the array of their pointers.
    _entities: (Vec<CString>, Vec<usize>),
}

struct Network {
    guid: String,
    /// Pre-formatted `party:<guid>` channel name so outbound sends don't allocate per packet.
    socket: Box<str>,
    descriptor: Descriptor,
    config: Box<NetConfig>,
    connected: bool,
    user: usize,
    local_endpoint: Option<usize>,
    /// Remote endpoints are shown once our own endpoint exists.
    remote: Vec<usize>,
    invitations: Vec<usize>,
    /// Remote devices shown in this network (for an endpoint or a chat control).
    devices: Vec<(usize, PeerId)>,
    /// Remote chat controls shown in it, our chat controls connected to it, and ours
    /// waiting for it to connect (with their async ids).
    chats: Vec<usize>,
    local_chats: Vec<usize>,
    pending_chats: Vec<(usize, usize)>,
    /// Our user's authentication, waiting for the owner's verdict (auth.rs).
    auth: Option<auth::Pending>,
    /// Our endpoint's creation, made before our user was in: Party queues an endpoint
    /// until the device is authenticated, so its completion (the user and the async id)
    /// is told once it is.
    held_endpoint: Option<(usize, usize)>,
    /// The game's async identifier from PartyConnectToNetwork, for its completion.
    connect_async: usize,
}

/// A queued change's struct with room after it: bindings may read every change as their
/// state change union, as many bytes as its largest member (PlayFab's open-source Unity
/// plugin, PartyCSharpSDK.Interop, reads `PARTY_STATE_CHANGE_UNION`: 440 bytes on x64,
/// PARTY_CREATE_NEW_NETWORK_COMPLETED_STATE_CHANGE). A change only its own size ends
/// wherever the heap puts it, and a read past it that crosses into an unmapped page
/// crashes the game (seen joining a network a second time). The change is kept as
/// zeroed words with the struct at their start, so the queueing code isn't stamped out
/// once per change type.
const UNION_ROOM: usize = 1024;

/// One queued state change: the struct, plus memory it points into.
struct Change {
    /// Kept as `Vec<u64>` (not `Box<[u64]>`) so moving `Change` does not retag raw
    /// pointers derived from the heap buffer (such as `ptr` or inline `receivers`).
    _data: Vec<u64>,
    ptr: usize,
    _bytes: Vec<u8>,
    _ptrs: Vec<usize>,
    _texts: Vec<CString>,
}

/// One batch of changes handed to the game: the array it got, the changes it hasn't
/// returned yet, and the handles to forget once it has returned them all.
struct Batch {
    /// Not read again, only kept alive: the game reads it.
    _ptrs: Vec<usize>,
    changes: Vec<Change>,
    forget: Vec<usize>,
    has_non_message: bool,
}

#[derive(Default)]
struct State {
    initialized: bool,
    local_device: usize,
    users: HashMap<usize, User>,
    devices: HashMap<usize, Device>,
    networks: HashMap<usize, Network>,
    endpoints: HashMap<usize, Endpoint>,
    invitations: HashMap<usize, Invitation>,
    contexts: HashMap<usize, usize>,
    /// Networks we created and haven't connected to yet: guid -> (config, invitation id,
    /// the entity ids it is for, its revocability).
    hosted: HashMap<String, (NetConfig, String, Vec<String>, u32)>,
    hosted_order: VecDeque<String>,
    queue: Vec<Change>,
    queue_has_non_message: bool,
    /// Batches handed out by PartyStartProcessingStateChanges that the game hasn't
    /// returned all of yet, oldest first. Games may hold several, and return their
    /// changes out of order or a few at a time.
    in_flight: VecDeque<Batch>,
    /// Handles to forget once the game has seen the changes that destroyed them, for
    /// changes still queued (each batch carries those for its own changes).
    forget: Vec<usize>,
    /// Arrays handed out by Get* functions. Party only promises them until the next
    /// PartyStartProcessingStateChanges, so all are kept until then.
    lists: Vec<Vec<usize>>,
    /// A batch was let go for being past MAX_BATCHES (logged once).
    batches_dropped: bool,
    regions: Vec<Region>,
    /// Chat controls (ours and remote ones), in creation order, and audio streams.
    chats: HashMap<usize, chat::Chat>,
    chat_order: Vec<usize>,
    streams: HashMap<usize, chat::Stream>,
    /// The game made a chat control: from then on remote ones are shown and room
    /// traffic is pumped. Until then Party behaves as it did without chat.
    chat_used: bool,
    /// Endpoint messages that came before their sender's endpoint (or ours) was shown,
    /// oldest first, with when they came.
    early: VecDeque<(Packet, Instant)>,
    /// Who has a message in `early`, by (sender, network): a later message from them
    /// waits behind it. A set, not a scan of `early`: with thousands waiting, a scan
    /// per message made each pump quadratic on the game thread.
    early_from: HashSet<(PeerId, usize)>,
    traffic: Traffic,
    /// Members of networks we own that aren't let in yet, since when (auth.rs).
    unadmitted: HashMap<(String, PeerId), Instant>,
    auth_ticked: Option<Instant>,
    /// Connections to networks that are gone, failed once GONE_WAIT is over.
    gone: Vec<(usize, Instant)>,
}

/// Endpoint message counts since PartyInitialize, for the log's traffic summaries.
#[derive(Default)]
struct Traffic {
    sent: u64,
    sent_bytes: u64,
    /// Of `sent`, the ones that went over the connection's ordered stream.
    sent_ordered: u64,
    /// Messages to a target that PeerParty couldn't send (not in `sent`); core logs why,
    /// once per player.
    not_sent: u64,
    received: u64,
    received_bytes: u64,
    /// Of `received`, the ones that waited for an endpoint first.
    waited: u64,
    dropped: u64,
    /// sent + received + dropped at the last summary, and when that was.
    logged: u64,
    last: Option<Instant>,
}

impl State {
    /// Logs the endpoint traffic so far, when there's been any since the last summary.
    fn log_traffic(&mut self, why: &str) {
        let waiting = self.early.len();
        let t = &mut self.traffic;
        t.last = Some(Instant::now());
        let total = t.sent + t.not_sent + t.received + t.dropped;
        if total == t.logged {
            return;
        }
        t.logged = total;
        log!(
            "party-lan traffic ({why}): sent {} messages ({} bytes; {} ordered), not sent {}, received {} ({} bytes; {} waited for an endpoint), dropped {}, {waiting} waiting now",
            t.sent,
            t.sent_bytes,
            t.sent_ordered,
            t.not_sent,
            t.received,
            t.received_bytes,
            t.waited,
            t.dropped
        );
    }

    /// Counts and logs (throttled) an endpoint message the game won't get.
    fn drop_message(&mut self, p: &Packet, why: &str) {
        self.traffic.dropped += 1;
        let n = self.traffic.dropped;
        if n <= 8 || n.is_power_of_two() {
            log!(
                "party-lan dropped a message from {} ({} bytes; {n} dropped so far): {why}",
                p.peer,
                p.data.len().saturating_sub(1)
            );
        }
    }
}

// SAFETY: Only plain data and handles are stored; raw pointers are kept as usize.
unsafe impl Send for State {}

static STATE: LazyLock<peerparty_core::sync::traced::Mutex<State>> = LazyLock::new(|| {
    peerparty_core::sync::traced::Mutex::new("playfab.party.state", Default::default())
});
static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(0x5041_0000);
static LOADED: AtomicBool = AtomicBool::new(false);
static UNIFIED: AtomicBool = AtomicBool::new(false);
const PARTY_HANDLE: usize = 0x5041_7254;

fn handle() -> usize {
    NEXT_HANDLE.fetch_add(0x10, Ordering::Relaxed)
}

/// Whether the game has a PlayFab Party library loaded (and PeerParty took it over).
pub fn loaded() -> bool {
    LOADED.load(Ordering::Relaxed)
}

pub(super) fn detect_unified(base: usize, exports: &[Export], core_loaded: bool) -> bool {
    crate::playfab::common::imports_playfab_core(base)
        || (core_loaded
            && !exports.iter().any(|e| {
                e.name == "PartyCreateLocalUserWithEntityType"
                    || e.name == "PartyLocalUserUpdateEntityToken"
            }))
}

/// Attaches PlayFab Party stand-in exports on x64 targets.
pub fn attach(base: usize, module_name: &str, exports: &[Export]) -> HashSet<usize> {
    // The generic answers (one body for any number of arguments) are only right where
    // the caller cleans the stack (x64); in a 32-bit game's stdcall they would unbalance
    // it. Until those have exact signatures, a 32-bit game keeps its own SDK.
    if cfg!(target_arch = "x86") {
        log!(
            "party-lan: off in 32-bit games (its stand-ins are x64-only for now): {module_name} runs as it is"
        );
        return HashSet::new();
    }
    let unified = detect_unified(base, exports, crate::playfab::common::core_is_loaded());
    UNIFIED.store(unified, Ordering::Relaxed);
    crate::swap::register(base, module_name, resolve);
    net::subscribe(Front::Party);
    LOADED.store(true, Ordering::Relaxed);
    let ours = exports
        .iter()
        .filter(|e| e.name.starts_with("Party"))
        .count();
    let abi = if unified {
        "Unified SDK v2"
    } else {
        "Standalone SDK v1"
    };
    log!(
        "party-lan on for {module_name} ({abi}): {ours} Party functions are PeerParty's (chat carried; transcription and text-to-speech report unsupported)"
    );
    HashSet::new()
}

fn trace(name: &str, detail: impl FnOnce() -> String) {
    crate::log::throttled(name, 4, |n| {
        log!("party-lan call {name} n={n} {}", detail());
    });
}

// ---- helpers ----

fn fixed<const N: usize>(s: &str) -> [u8; N] {
    let mut out = [0u8; N];
    crate::sys::ffi::copy_cstr_slice(&mut out, s);
    out
}

fn fixed_str(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(b.get(..end).unwrap_or(b)).to_string()
}

fn descriptor_for(guid: &str) -> Descriptor {
    Descriptor {
        id: fixed(guid),
        region: fixed(REGION),
        opaque: [0; 301],
    }
}

pub(super) use crate::playfab::common::new_guid;

fn uid_of(peer: PeerId) -> u16 {
    u16::from_le_bytes([peer.0[0], peer.0[1]]) | 1
}

/// The unique identifier our endpoint takes in a network whose other members have
/// `taken`: the one from our id unless it's taken, else the next free one after it
/// (identifiers are odd, never 0).
fn choose_uid(me: PeerId, taken: &[u16]) -> u16 {
    let mut uid = uid_of(me);
    for _ in 0..0x8000 {
        if !taken.contains(&uid) {
            return uid;
        }
        uid = uid.wrapping_add(2) | 1;
    }
    uid_of(me)
}

/// The identifiers the members of a network published (`UID_KEY`), by member.
fn published_uids(lan: &peerparty_core::Lan, guid: &str) -> HashMap<PeerId, u16> {
    lan.lobby(guid)
        .map(|l| {
            l.members
                .iter()
                .filter_map(|m| {
                    peerparty_core::find_attr(&m.attrs, UID_KEY)
                        .and_then(|a| a.value.text().parse::<u16>().ok())
                        .map(|u| (m.id, u))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) use crate::playfab::common::cstring;

/// # Safety
/// If `p` is non-null, it must point to a readable NUL-terminated C string.
unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        crate::sys::read::cstr(p as usize).unwrap_or_default()
    }
}

/// The entity ids an invitation configuration names (none: it's for anyone).
///
/// # Safety
/// If `c` is non-null, it must point to a valid `InvitationConfig`, and if its
/// `entity_ids` pointer is non-null it must point to `entity_count` (clamped to
/// 1024) valid `*const c_char` pointers (each null or NUL-terminated).
unsafe fn invitation_entities(c: *const InvitationConfig) -> Vec<String> {
    if c.is_null() {
        return Vec::new();
    }
    // SAFETY: Caller guarantees `c` is valid for reads when non-null.
    let (n, p) = unsafe { ((*c).entity_count, (*c).entity_ids as *const *const c_char) };
    if p.is_null() {
        return Vec::new();
    }
    (0..n.min(1024) as usize)
        // SAFETY: Caller guarantees `p` holds at least `n.min(1024)` valid string pointers.
        .map(|i| unsafe { text(*p.add(i)) })
        .filter(|e| !e.is_empty())
        .collect()
}

/// # Safety
/// If `out` is non-null, it must be valid for writing a `T` (possibly unaligned).
unsafe fn put<T>(out: *mut T, v: T) {
    if !out.is_null() {
        // SAFETY: Caller guarantees `out` is valid for unaligned writes when non-null.
        unsafe { out.write_unaligned(v) };
    }
}

impl State {
    fn push<T: std::any::Any + Send>(&mut self, c: T) {
        self.push_with(c, Vec::new(), Vec::new(), None, |_, _, _, _| {});
    }

    /// Queues a change whose struct points into `bytes`, `ptrs` or `text`;
    /// `fix` gets their final addresses.
    fn push_with<T: std::any::Any + Send>(
        &mut self,
        c: T,
        bytes: Vec<u8>,
        ptrs: Vec<usize>,
        text: Option<CString>,
        fix: impl FnOnce(&mut T, usize, usize, usize),
    ) {
        self.push_full(c, bytes, ptrs, text.into_iter().collect(), |c, b, p, t| {
            fix(c, b, p, t.first().copied().unwrap_or(0));
        });
    }

    /// `push_with` for changes pointing at several strings.
    fn push_full<T: std::any::Any + Send>(
        &mut self,
        c: T,
        bytes: Vec<u8>,
        ptrs: Vec<usize>,
        texts: Vec<CString>,
        fix: impl FnOnce(&mut T, usize, usize, &[usize]),
    ) {
        // Changes are plain C structs: nothing to drop, nothing aligned past a word.
        const { assert!(!std::mem::needs_drop::<T>() && std::mem::align_of::<T>() <= 8) };
        let mut data = change_room(std::mem::size_of::<T>());
        let at = data.as_mut_ptr() as *mut T;
        // SAFETY: `change_room` allocates 8-byte-aligned zeroed storage sized for `T`
        // plus `UNION_ROOM`, and the const assert ensures `align_of::<T>() <= 8`.
        unsafe { at.write(c) };
        let t: Vec<usize> = texts.iter().map(|t| t.as_ptr() as usize).collect();
        fix(
            // SAFETY: `at` was just initialized with `c` and is exclusively borrowed here.
            unsafe { &mut *at },
            bytes.as_ptr() as usize,
            ptrs.as_ptr() as usize,
            &t,
        );
        self.queue_change(data, bytes, ptrs, texts);
    }

    /// Queues a `MessageReceived` change keeping the original packet buffer (skipping
    /// its leading flags byte) and storing the single local receiver inline in the
    /// heap-allocated change buffer so neither allocates or copies per packet.
    fn push_message_received(&mut self, mut c: MessageReceived, bytes: Vec<u8>, local: usize) {
        const {
            assert!(
                !std::mem::needs_drop::<MessageReceived>()
                    && std::mem::align_of::<MessageReceived>() <= 8
            );
        };
        let word_count = (std::mem::size_of::<MessageReceived>() + UNION_ROOM).div_ceil(8);
        let mut data = vec![0u64; word_count + 1];
        let base = data.as_mut_ptr();
        let receivers_ptr = base.wrapping_add(word_count);
        // SAFETY: `data` holds `word_count + 1` initialized `u64` words; `receivers_ptr` is
        // in-bounds and properly aligned for `usize` (`align_of::<usize>() <= 8`).
        unsafe { (receivers_ptr as *mut usize).write(local) };
        c.receivers = receivers_ptr as usize;
        c.buffer = if c.size == 0 {
            0
        } else {
            bytes.as_ptr().wrapping_add(1) as usize
        };
        let at = base as *mut MessageReceived;
        // SAFETY: `data` is 8-byte-aligned zeroed storage sized for `MessageReceived`
        // plus `UNION_ROOM` (plus 1 trailing word for `receivers`), and the const assert
        // ensures `align_of::<MessageReceived>() <= 8`.
        unsafe { at.write(c) };
        self.queue_change(data, bytes, Vec::new(), Vec::new());
    }

    #[inline(never)]
    fn queue_change(
        &mut self,
        data: Vec<u64>,
        bytes: Vec<u8>,
        ptrs: Vec<usize>,
        texts: Vec<CString>,
    ) {
        const MAX_QUEUED_CHANGES: usize = 4096;
        if self.queue.len() >= MAX_QUEUED_CHANGES {
            return;
        }
        let ptr = data.as_ptr() as usize;
        // SAFETY: Every queued change starts with a `u32` type tag inside `data`.
        let ty = unsafe { *(ptr as *const u32) };
        if ty != ENDPOINT_MESSAGE_RECEIVED && ty != DATA_BUFFERS_RETURNED {
            self.queue_has_non_message = true;
        }
        self.queue.push(Change {
            _data: data,
            ptr,
            _bytes: bytes,
            _ptrs: ptrs,
            _texts: texts,
        });
    }
}

/// Zeroed words for a change of `size` bytes and the union room after it.
#[inline(never)]
fn change_room(size: usize) -> Vec<u64> {
    vec![0u64; (size + UNION_ROOM).div_ceil(8)]
}
