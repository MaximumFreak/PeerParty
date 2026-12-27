//! EOS_CustomInvites on the LAN: custom invites (an opaque payload the game sets) and
//! "request to join", carried by PeerParty's LAN invites.
//!
//! A custom invite is a networked invite: a message carrying the sender's ProductUserId
//! and the payload the game set with `SetCustomInvite`; the receiver stores it and fires
//! `CustomInviteReceived`, and request to join is sent, accepted and rejected over the
//! same mesh. Struct layouts are from the SDK's eos_custominvites_types.h (1.19).
//!
//! On the LAN core an invite's connect string carries the message:
//! `peerparty:eosci:invite:<payload>`, `peerparty:eosci:rtj`, `peerparty:eosci:rtj-accept`,
//! `peerparty:eosci:rtj-reject` (net.rs routes them to the EOS front end only). As with
//! lobby and session invites, an invite is accepted at once (the game gets Received, then
//! Accepted, as if the player had accepted in Epic's overlay) unless PEERPARTY_INVITES=ask;
//! a request to join is likewise accepted at once when the game listens for the overlay's
//! "accepted".

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_char;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use peerparty_core::{Event, Lan, PeerId};

use super::abi::result::*;
use super::ids::{self, text};
use super::{Kind, call, for_each_listener, lan, later, trace};

pub(crate) const PREFIX: &str = "peerparty:eosci:";
const INVITE: &str = "peerparty:eosci:invite:";
const RTJ: &str = "peerparty:eosci:rtj";
const RTJ_ACCEPT: &str = "peerparty:eosci:rtj-accept";
const RTJ_REJECT: &str = "peerparty:eosci:rtj-reject";

/// EOS_CUSTOMINVITES_MAX_PAYLOAD_LENGTH.
const MAX_PAYLOAD: usize = 500;
const INVALID_REQUEST: i32 = 11;
/// EOS_ERequestToJoinResponse.
const RTJR_ACCEPTED: i32 = 0;
const RTJR_REJECTED: i32 = 1;

/// Whether a LAN invite's connect string is one of ours.
pub(crate) fn is_ours(connect: &str) -> bool {
    connect.starts_with(PREFIX)
}

/// The answer to a request to join (not something the player answers).
pub(crate) fn is_response(connect: &str) -> bool {
    matches!(parse(connect), Some(Message::Response(_)))
}

pub(crate) fn is_request(connect: &str) -> bool {
    matches!(parse(connect), Some(Message::RequestToJoin))
}

/// The player declined a request to join in the overlay.
pub(crate) fn decline_request(from: PeerId) {
    answer(from, false);
}

#[derive(Default)]
struct State {
    payload: Option<String>,
    /// Received invites not yet finalized: id -> (sender, payload).
    received: HashMap<String, (PeerId, String)>,
    next_id: u64,
    /// Requests to join we received and haven't answered (bounded FIFO).
    requests: VecDeque<PeerId>,
    /// Players we asked to join, and when: only they can answer (`ASKED_FOR`).
    asked: HashMap<PeerId, Instant>,
    /// Earliest expiry (`at + ASKED_FOR`) in `asked`, gating `retain` sweeps.
    next_asked_expire: Option<Instant>,
    rtj_disabled: bool,
}

/// How long a request to join we sent can be answered.
const ASKED_FOR: Duration = Duration::from_secs(600);
/// Players asked at once, and custom invites the game hasn't finalized: the oldest go
/// when there are more (each received invite is a peer's payload kept for the game).
const MAX_ASKED: usize = 64;
const MAX_RECEIVED: usize = 64;

impl State {
    fn note_asked_expire(&mut self, expire: Instant) {
        self.next_asked_expire = Some(self.next_asked_expire.map_or(expire, |cur| cur.min(expire)));
    }

    fn record_request(&mut self, peer: PeerId) {
        if self.requests.contains(&peer) {
            return;
        }
        while self.requests.len() >= MAX_RECEIVED {
            self.requests.pop_front();
        }
        self.requests.push_back(peer);
    }

    fn take_request(&mut self, peer: PeerId) -> bool {
        if let Some(i) = self.requests.iter().position(|p| *p == peer) {
            self.requests.remove(i);
            true
        } else {
            false
        }
    }

    fn ask(&mut self, peer: PeerId, now: Instant) {
        if self.next_asked_expire.is_some_and(|t| now >= t) {
            let mut next: Option<Instant> = None;
            self.asked.retain(|_, at| {
                let expire = *at + ASKED_FOR;
                if now < expire {
                    next = Some(next.map_or(expire, |cur| cur.min(expire)));
                    true
                } else {
                    false
                }
            });
            self.next_asked_expire = next;
        }
        while self.asked.len() >= MAX_ASKED {
            let Some(oldest) = self
                .asked
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(p, _)| *p)
            else {
                break;
            };
            self.asked.remove(&oldest);
        }
        self.asked.insert(peer, now);
        self.note_asked_expire(now + ASKED_FOR);
    }

    /// Whether `from` may answer a request to join (we asked them, lately); an answer
    /// uses the request up.
    fn answered_by(&mut self, from: PeerId, now: Instant) -> bool {
        let removed = self.asked.remove(&from);
        if self.asked.is_empty() {
            self.next_asked_expire = None;
        }
        removed.is_some_and(|at| now.duration_since(at) < ASKED_FOR)
    }

    /// Keeps a received custom invite for FinalizeInvite: its id.
    fn keep_received(&mut self, from: PeerId, payload: &str) -> String {
        while self.received.len() >= MAX_RECEIVED {
            let oldest = self
                .received
                .keys()
                .min_by_key(|id| invite_number(id))
                .cloned();
            let Some(oldest) = oldest else { break };
            self.received.remove(&oldest);
        }
        self.next_id += 1;
        let id = format!("peerparty-custom-invite-{}", self.next_id);
        self.received
            .insert(id.clone(), (from, payload.to_string()));
        id
    }
}

fn invite_number(id: &str) -> u64 {
    id.rsplit('-')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

static S: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new("eos.custominvites.s", Default::default()));

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct SetCustomInviteOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    Payload: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct SendCustomInviteOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    TargetUserIds: *const usize,
    TargetUserIdsCount: u32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct SendCustomInviteInfo {
    ResultCode: i32,
    ClientData: usize,
    LocalUserId: usize,
    TargetUserIds: *const usize,
    TargetUserIdsCount: u32,
}

/// OnCustomInviteReceived / Accepted / Rejected callback info (one layout).
#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct CustomInviteInfo {
    ClientData: usize,
    /// The user that sent the invite.
    TargetUserId: usize,
    /// The local recipient.
    LocalUserId: usize,
    CustomInviteId: *const c_char,
    Payload: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct FinalizeInviteOptions {
    ApiVersion: i32,
    TargetUserId: usize,
    LocalUserId: usize,
    CustomInviteId: *const c_char,
    ProcessingResult: i32,
}

/// SendRequestToJoin / AcceptRequestToJoin / RejectRequestToJoin options.
#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct LocalTargetOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    TargetUserId: usize,
}

/// Completion info of those three: ResultCode, ClientData, LocalUserId, TargetUserId.
type LocalTargetInfo = super::abi::CompletionTwoIds;

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct RequestToJoinReceivedInfo {
    ClientData: usize,
    FromUserId: usize,
    ToUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct RequestToJoinResponseInfo {
    ClientData: usize,
    FromUserId: usize,
    ToUserId: usize,
    Response: i32,
}

/// OnRequestToJoinAccepted / Rejected (the overlay's answer): TargetUserId sent the request.
#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct RequestToJoinOverlayInfo {
    ClientData: usize,
    TargetUserId: usize,
    LocalUserId: usize,
}

pub(super) fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_CustomInvites_SetCustomInvite" => set_custom_invite as *const () as usize,
        "EOS_CustomInvites_SendCustomInvite" => send_custom_invite as *const () as usize,
        "EOS_CustomInvites_FinalizeInvite" => finalize_invite as *const () as usize,
        "EOS_CustomInvites_SendRequestToJoin" => send_request_to_join as *const () as usize,
        "EOS_CustomInvites_AcceptRequestToJoin" => accept_request_to_join as *const () as usize,
        "EOS_CustomInvites_RejectRequestToJoin" => reject_request_to_join as *const () as usize,
        "EOS_CustomInvites_DisableRequestToJoin" => disable_request_to_join as *const () as usize,
        "EOS_CustomInvites_AddNotifyCustomInviteReceived" => notify_received as *const () as usize,
        "EOS_CustomInvites_AddNotifyCustomInviteAccepted" => notify_accepted as *const () as usize,
        "EOS_CustomInvites_AddNotifyCustomInviteRejected" => notify_rejected as *const () as usize,
        "EOS_CustomInvites_AddNotifyRequestToJoinReceived" => {
            notify_rtj_received as *const () as usize
        }
        "EOS_CustomInvites_AddNotifyRequestToJoinResponseReceived" => {
            notify_rtj_response as *const () as usize
        }
        "EOS_CustomInvites_AddNotifyRequestToJoinAccepted" => {
            notify_rtj_accepted as *const () as usize
        }
        "EOS_CustomInvites_AddNotifyRequestToJoinRejected" => {
            notify_rtj_rejected as *const () as usize
        }
        // Only for integrated platforms that manage their own sessions; never fires here.
        "EOS_CustomInvites_AddNotifySendCustomNativeInviteRequested" => {
            notify_never as *const () as usize
        }
        n if n.starts_with("EOS_CustomInvites_RemoveNotify") => remove_notify as *const () as usize,
        _ => return None,
    })
}

/// Sends one of our messages to a LAN player. False if it isn't one.
fn send_to(peer: PeerId, connect: &str) -> bool {
    lan().is_some_and(|l| l.invite(Some(peer), connect, None) > 0)
}

fn me() -> Option<PeerId> {
    lan().map(|l| l.me())
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_custom_invite(_h: usize, o: *const SetCustomInviteOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is non-null and points to a caller-provided `SetCustomInviteOptions`.
        let payload = unsafe { text((*o).Payload) }.unwrap_or_default();
        if payload.len() > MAX_PAYLOAD {
            return INVALID_PARAMETERS;
        }
        trace("EOS_CustomInvites_SetCustomInvite", || format!("payload={payload:?}"));
        super::lock_sdk(&S, "eos.custominvites.s").payload = Some(payload);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_custom_invite(_h: usize, o: *const SendCustomInviteOptions, cd: usize, cb: usize) {
        let (local, targets) = if o.is_null() {
            (0, Vec::new())
        } else {
            // SAFETY: `o` is non-null and points to a caller-provided `SendCustomInviteOptions`.
            let o = unsafe { &*o };
            // SAFETY: `TargetUserIds` / `TargetUserIdsCount` are bounded and validated by `read_unaligned_vec`.
            let targets = unsafe {
                crate::sys::ffi::read_unaligned_vec(o.TargetUserIds, o.TargetUserIdsCount as usize, 1024)
            }
            .unwrap_or_default();
            (o.LocalUserId, targets)
        };
        let payload = super::lock_sdk(&S, "eos.custominvites.s").payload.clone();
        let r = match payload {
            _ if targets.is_empty() => INVALID_PARAMETERS,
            // The SDK wants SetCustomInvite first.
            None => INVALID_REQUEST,
            Some(p) => {
                let connect = format!("{INVITE}{p}");
                let sent = targets
                    .iter()
                    .filter_map(|t| ids::peer_of_puid(*t))
                    .filter(|peer| send_to(*peer, &connect))
                    .count();
                trace("EOS_CustomInvites_SendCustomInvite", || format!("to {sent} of {} target(s)", targets.len()));
                if sent > 0 { SUCCESS } else { NOT_FOUND }
            }
        };
        later(move || {
            let info = SendCustomInviteInfo {
                ResultCode: r,
                ClientData: cd,
                LocalUserId: local,
                TargetUserIds: if targets.is_empty() { std::ptr::null() } else { targets.as_ptr() },
                TargetUserIdsCount: targets.len() as u32,
            };
            // SAFETY: `cb` is the game's EOS completion callback for `SendCustomInviteInfo`.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn finalize_invite(_h: usize, o: *const FinalizeInviteOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is non-null and points to a caller-provided `FinalizeInviteOptions`.
        let id = unsafe { text((*o).CustomInviteId) }.unwrap_or_default();
        if super::lock_sdk(&S, "eos.custominvites.s").received.remove(&id).is_some() { SUCCESS } else { NOT_FOUND }
    }
}

fn local_target(o: *const LocalTargetOptions) -> (usize, usize) {
    if o.is_null() {
        (0, 0)
    } else {
        // SAFETY: `o` is non-null and points to a caller-provided `LocalTargetOptions`.
        unsafe { ((*o).LocalUserId, (*o).TargetUserId) }
    }
}

fn complete(cb: usize, cd: usize, r: i32, local: usize, target: usize) {
    later(move || {
        let info = LocalTargetInfo {
            ResultCode: r,
            ClientData: cd,
            First: local,
            Second: target,
        };
        // SAFETY: `cb` is the game's EOS completion callback for `LocalTargetInfo`.
        unsafe { call(cb, &info) };
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_request_to_join(_h: usize, o: *const LocalTargetOptions, cd: usize, cb: usize) {
        let (local, target) = local_target(o);
        let r = match ids::peer_of_puid(target) {
            Some(peer) if send_to(peer, RTJ) => {
                super::lock_sdk(&S, "eos.custominvites.s").ask(peer, Instant::now());
                SUCCESS
            }
            Some(_) => NOT_FOUND,
            None => INVALID_PARAMETERS,
        };
        trace("EOS_CustomInvites_SendRequestToJoin", || format!("result={r}"));
        complete(cb, cd, r, local, target);
    }
}

/// Answers a request to join we received; false if there was none from that player.
fn answer(peer: PeerId, accept: bool) -> bool {
    if !super::lock_sdk(&S, "eos.custominvites.s").take_request(peer) {
        return false;
    }
    send_to(peer, if accept { RTJ_ACCEPT } else { RTJ_REJECT })
}

/// Shared implementation for `accept_request_to_join` and `reject_request_to_join`.
///
/// # Safety
/// If `o` is non-null, it must point to a readable `LocalTargetOptions`.
unsafe fn respond_request_to_join(
    o: *const LocalTargetOptions,
    accept: bool,
    cd: usize,
    cb: usize,
) {
    // SAFETY: Caller upholds `local_target`'s pointer contract.
    let (local, target) = local_target(o);
    let r = match ids::peer_of_puid(target) {
        // Already answered (accepted at once on arrival) is still a success.
        Some(peer) => {
            answer(peer, accept);
            SUCCESS
        }
        None => INVALID_PARAMETERS,
    };
    complete(cb, cd, r, local, target);
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn accept_request_to_join(_h: usize, o: *const LocalTargetOptions, cd: usize, cb: usize) {
        // SAFETY: Forwarded from EOS caller.
        unsafe { respond_request_to_join(o, true, cd, cb) };
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn reject_request_to_join(_h: usize, o: *const LocalTargetOptions, cd: usize, cb: usize) {
        // SAFETY: Forwarded from EOS caller.
        unsafe { respond_request_to_join(o, false, cd, cb) };
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn disable_request_to_join(_h: usize, _o: usize) -> i32 {
        super::lock_sdk(&S, "eos.custominvites.s").rtj_disabled = true;
        SUCCESS
    }
}

super::shared_handles::eos_notify_pair! {
    remove: remove_notify;
    notify_received => Kind::CustomInviteReceived,
    notify_accepted => Kind::CustomInviteAccepted,
    notify_rejected => Kind::CustomInviteRejected,
    notify_rtj_received => Kind::RequestToJoinReceived,
    notify_rtj_response => Kind::RequestToJoinResponse,
    notify_rtj_accepted => Kind::RequestToJoinAccepted,
    notify_rtj_rejected => Kind::RequestToJoinRejected,
    notify_never => Kind::Never,
}

/// A custom invite arrived: Received, then Accepted when the player accepts it (at once
/// with auto-accept on; see invite.rs).
fn receive_invite(from: PeerId, connect: &str, payload: &str) {
    let Some(me) = me() else { return };
    // Games size their buffers by the SDK's limit; a sender can't go over it.
    if payload.len() > MAX_PAYLOAD {
        trace("CustomInviteReceived", || {
            format!("from {from}: dropped, a payload of {} bytes", payload.len())
        });
        return;
    }
    let decision = crate::invite::decision(from, connect, None);
    let id = super::lock_sdk(&S, "eos.custominvites.s").keep_received(from, payload);
    trace("CustomInviteReceived", || {
        format!("{id} from {from}: {payload:?}")
    });
    let c_id = std::ffi::CString::new(id.replace('\0', "")).unwrap_or_default();
    let c_payload = std::ffi::CString::new(payload.replace('\0', "")).unwrap_or_default();
    let info = |cd| CustomInviteInfo {
        ClientData: cd,
        TargetUserId: ids::puid(from),
        LocalUserId: ids::puid(me),
        CustomInviteId: c_id.as_ptr(),
        Payload: c_payload.as_ptr(),
    };
    if decision.received() {
        for_each_listener(Kind::CustomInviteReceived, None, |f, cd| {
            // SAFETY: `f` was registered via `EOS_CustomInvites_AddNotifyCustomInviteReceived`.
            unsafe { call(f, &info(cd)) };
        });
    }
    if !decision.accept() {
        return;
    }
    for_each_listener(Kind::CustomInviteAccepted, None, |f, cd| {
        // SAFETY: `f` was registered via `EOS_CustomInvites_AddNotifyCustomInviteAccepted`.
        unsafe { call(f, &info(cd)) };
    });
}

/// A request to join arrived. When the player accepts it (at once with auto-accept on),
/// the requester hears it was accepted and a game listening for the overlay's acceptance
/// gets it; otherwise the game's own Accept / RejectRequestToJoin answers.
fn receive_request(from: PeerId, connect: &str) {
    let Some(me) = me() else { return };
    if super::lock_sdk(&S, "eos.custominvites.s").rtj_disabled {
        trace("RequestToJoinReceived", || {
            format!("from {from}: ignored, the game disabled requests to join")
        });
        return;
    }
    let decision = crate::invite::decision(from, connect, None);
    super::lock_sdk(&S, "eos.custominvites.s").record_request(from);
    trace("RequestToJoinReceived", || format!("from {from}"));
    if decision.received() {
        for_each_listener(Kind::RequestToJoinReceived, None, |f, cd| {
            let info = RequestToJoinReceivedInfo {
                ClientData: cd,
                FromUserId: ids::puid(from),
                ToUserId: ids::puid(me),
            };
            // SAFETY: `f` was registered via `EOS_CustomInvites_AddNotifyRequestToJoinReceived`.
            unsafe { call(f, &info) };
        });
    }
    if !decision.accept() || !answer(from, true) {
        return;
    }
    for_each_listener(Kind::RequestToJoinAccepted, None, |f, cd| {
        let info = RequestToJoinOverlayInfo {
            ClientData: cd,
            TargetUserId: ids::puid(from),
            LocalUserId: ids::puid(me),
        };
        // SAFETY: `f` was registered via `EOS_CustomInvites_AddNotifyRequestToJoinAccepted`.
        unsafe { call(f, &info) };
    });
}

fn receive_response(from: PeerId, accepted: bool) {
    let Some(me) = me() else { return };
    if !super::lock_sdk(&S, "eos.custominvites.s").answered_by(from, Instant::now()) {
        trace("RequestToJoinResponseReceived", || {
            format!("from {from}: dropped, we didn't ask them")
        });
        return;
    }
    trace("RequestToJoinResponseReceived", || {
        format!("from {from}: accepted={accepted}")
    });
    for_each_listener(Kind::RequestToJoinResponse, None, |f, cd| {
        let info = RequestToJoinResponseInfo {
            ClientData: cd,
            FromUserId: ids::puid(from),
            ToUserId: ids::puid(me),
            Response: if accepted {
                RTJR_ACCEPTED
            } else {
                RTJR_REJECTED
            },
        };
        // SAFETY: `f` was registered via `EOS_CustomInvites_AddNotifyRequestToJoinResponseReceived`.
        unsafe { call(f, &info) };
    });
}

/// What a LAN invite's connect string asks for, if it is one of ours.
#[derive(Debug, PartialEq, Eq)]
enum Message<'a> {
    Invite(&'a str),
    RequestToJoin,
    Response(bool),
}

fn parse(connect: &str) -> Option<Message<'_>> {
    if let Some(p) = connect.strip_prefix(INVITE) {
        return Some(Message::Invite(p));
    }
    match connect {
        RTJ => Some(Message::RequestToJoin),
        RTJ_ACCEPT => Some(Message::Response(true)),
        RTJ_REJECT => Some(Message::Response(false)),
        _ => None,
    }
}

pub fn on_event(_lan: &Lan, ev: &Event) {
    match ev {
        Event::PeerLeft(peer) => {
            super::lock_sdk(&S, "eos.custominvites.s").take_request(*peer);
        }
        Event::Invite {
            from,
            connect,
            lobby: None,
        } => match parse(connect) {
            Some(Message::Invite(p)) => receive_invite(*from, connect, p),
            Some(Message::RequestToJoin) => receive_request(*from, connect),
            Some(Message::Response(a)) => receive_response(*from, a),
            None => {}
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_pointer_width = "64")]
    use std::mem::offset_of;

    #[test]
    fn messages_round_trip_and_stay_ours() {
        assert_eq!(
            parse("peerparty:eosci:invite:{\"lobby\":\"x\"}"),
            Some(Message::Invite("{\"lobby\":\"x\"}"))
        );
        assert_eq!(parse("peerparty:eosci:invite:"), Some(Message::Invite("")));
        assert_eq!(parse(RTJ), Some(Message::RequestToJoin));
        assert_eq!(parse(RTJ_ACCEPT), Some(Message::Response(true)));
        assert_eq!(parse(RTJ_REJECT), Some(Message::Response(false)));
        assert_eq!(parse("+connect_lobby 123"), None);
        assert!(is_ours(RTJ) && is_ours(INVITE) && !is_ours("lobby=abc"));
    }

    /// Only a player we asked to join answers, once, and not after `ASKED_FOR`.
    #[test]
    fn only_players_we_asked_answer_a_request_to_join() {
        let mut s = State::default();
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        let t0 = Instant::now();
        assert!(!s.answered_by(a, t0), "nobody asked");
        s.ask(a, t0);
        assert!(!s.answered_by(b, t0), "someone else");
        assert!(s.answered_by(a, t0 + Duration::from_secs(5)));
        assert!(!s.answered_by(a, t0 + Duration::from_secs(6)), "used up");
        s.ask(a, t0);
        assert!(!s.answered_by(a, t0 + ASKED_FOR), "too late");
        for n in 0..200u8 {
            s.ask(PeerId([n; 16]), t0 + Duration::from_millis(u64::from(n)));
        }
        assert_eq!(s.asked.len(), MAX_ASKED);
        assert!(
            s.asked.contains_key(&PeerId([199; 16])),
            "the newest are kept"
        );
    }

    #[test]
    fn asked_expire_gate_handles_fast_path_boundary_partial_and_refresh() {
        let mut s = State::default();
        let (a, b, c) = (PeerId([10; 16]), PeerId([11; 16]), PeerId([12; 16]));
        let t0 = Instant::now();

        // Empty map.
        assert_eq!(s.next_asked_expire, None);
        assert!(!s.answered_by(a, t0));
        assert_eq!(s.next_asked_expire, None);

        // First insert and unexpired fast-path keep the earliest deadline.
        s.ask(a, t0);
        assert_eq!(s.next_asked_expire, Some(t0 + ASKED_FOR));
        let t1 = t0 + Duration::from_secs(10);
        s.ask(b, t1);
        assert_eq!(s.next_asked_expire, Some(t0 + ASKED_FOR));
        assert!(s.asked.contains_key(&a) && s.asked.contains_key(&b));

        // Just before expiry does not evict `a`.
        let just_before = t0 + ASKED_FOR - Duration::from_millis(1);
        s.ask(c, just_before);
        assert_eq!(s.next_asked_expire, Some(t0 + ASKED_FOR));
        assert!(s.asked.contains_key(&a));

        // Exact boundary `now == t0 + ASKED_FOR` sweeps `a` and advances to `b`'s expiry.
        let exact = t0 + ASKED_FOR;
        s.ask(c, exact);
        assert!(!s.asked.contains_key(&a));
        assert!(s.asked.contains_key(&b) && s.asked.contains_key(&c));
        assert_eq!(s.next_asked_expire, Some(t1 + ASKED_FOR));

        // Answering the remaining peers resets `next_asked_expire` to `None`.
        assert!(s.answered_by(b, t1 + Duration::from_secs(1)));
        assert!(s.answered_by(c, exact + Duration::from_secs(1)));
        assert_eq!(s.next_asked_expire, None);

        // Refresh before expiry survives the old deadline and advances on sweep.
        s.ask(a, t0);
        let t_refresh = t0 + Duration::from_secs(30);
        s.ask(a, t_refresh);
        assert_eq!(s.next_asked_expire, Some(t0 + ASKED_FOR));
        s.ask(b, t0 + ASKED_FOR);
        assert!(s.asked.contains_key(&a) && s.asked.contains_key(&b));
        assert_eq!(s.next_asked_expire, Some(t_refresh + ASKED_FOR));
    }

    #[test]
    fn received_invites_are_bounded() {
        let mut s = State::default();
        let from = PeerId([3; 16]);
        let ids: Vec<String> = (0..100).map(|_| s.keep_received(from, "{}")).collect();
        assert_eq!(s.received.len(), MAX_RECEIVED);
        assert!(!s.received.contains_key(&ids[0]), "the oldest went");
        assert!(s.received.contains_key(&ids[99]));
        assert_eq!(invite_number(&ids[99]), 100);
    }

    #[test]
    fn received_requests_are_bounded_deduped_and_removable() {
        let mut s = State::default();
        let dup = PeerId([0xaa; 16]);
        s.record_request(dup);
        s.record_request(dup);
        assert_eq!(s.requests.len(), 1);
        assert!(s.take_request(dup));
        assert!(!s.take_request(dup));

        for n in 0..100u8 {
            s.record_request(PeerId([n; 16]));
        }
        assert_eq!(s.requests.len(), MAX_RECEIVED);
        assert!(!s.requests.contains(&PeerId([0; 16])), "oldest evicted");
        assert!(s.requests.contains(&PeerId([99; 16])));
    }

    /// Offsets on x64 per eos_custominvites_types.h (pack 8).
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn structs_match_the_sdk() {
        assert_eq!(offset_of!(SendCustomInviteOptions, TargetUserIds), 16);
        assert_eq!(offset_of!(SendCustomInviteOptions, TargetUserIdsCount), 24);
        assert_eq!(size_of::<SendCustomInviteInfo>(), 40);
        assert_eq!(offset_of!(CustomInviteInfo, Payload), 32);
        assert_eq!(offset_of!(FinalizeInviteOptions, ProcessingResult), 32);
        assert_eq!(offset_of!(RequestToJoinResponseInfo, Response), 24);
        assert_eq!(offset_of!(LocalTargetOptions, TargetUserId), 16);
    }

    #[test]
    fn set_custom_invite_validates_null_and_max_payload_and_finalize_removes_once() {
        let _guard = super::super::test_lock();
        let prev_payload = crate::eos::lock_sdk(&S, "eos.custominvites.s")
            .payload
            .clone();
        assert_eq!(
            // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
            unsafe { set_custom_invite(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );

        let exact = std::ffi::CString::new("a".repeat(MAX_PAYLOAD)).unwrap();
        let ok_opts = SetCustomInviteOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            Payload: exact.as_ptr(),
        };
        // SAFETY: `ok_opts` is a valid stack struct with a live NUL-terminated payload.
        assert_eq!(unsafe { set_custom_invite(0, &ok_opts) }, SUCCESS);

        let too_long = std::ffi::CString::new("a".repeat(MAX_PAYLOAD + 1)).unwrap();
        let bad_opts = SetCustomInviteOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            Payload: too_long.as_ptr(),
        };
        assert_eq!(
            // SAFETY: `bad_opts` is a valid stack struct with a live NUL-terminated payload.
            unsafe { set_custom_invite(0, &bad_opts) },
            INVALID_PARAMETERS
        );

        assert_eq!(
            // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
            unsafe { finalize_invite(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        let id = crate::eos::lock_sdk(&S, "eos.custominvites.s")
            .keep_received(PeerId([0x61; 16]), "hello");
        let cid = std::ffi::CString::new(id).unwrap();
        let fin = FinalizeInviteOptions {
            ApiVersion: 1,
            TargetUserId: 0,
            LocalUserId: 0,
            CustomInviteId: cid.as_ptr(),
            ProcessingResult: SUCCESS,
        };
        // SAFETY: `fin` is a valid stack struct with a live NUL-terminated `CustomInviteId`.
        assert_eq!(unsafe { finalize_invite(0, &fin) }, SUCCESS);
        // SAFETY: `fin` is still valid; repeating finalization returns `NOT_FOUND`.
        assert_eq!(unsafe { finalize_invite(0, &fin) }, NOT_FOUND);
        crate::eos::lock_sdk(&S, "eos.custominvites.s").payload = prev_payload;
    }

    #[test]
    fn send_custom_invite_and_request_to_join_validate_null_and_overflow_targets() {
        let _guard = super::super::test_lock();
        let prev_rtj = crate::eos::lock_sdk(&S, "eos.custominvites.s").rtj_disabled;
        use std::sync::atomic::{AtomicI32, Ordering};
        static SEND_RES: AtomicI32 = AtomicI32::new(-1);
        static RTJ_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_send(info: *const SendCustomInviteInfo) {
            // SAFETY: `send_custom_invite` passes a valid `&SendCustomInviteInfo`.
            SEND_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }
        unsafe extern "system" fn on_rtj(info: *const LocalTargetInfo) {
            // SAFETY: `complete` passes a valid `&LocalTargetInfo`.
            RTJ_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }

        // Null options and overflow count both produce INVALID_PARAMETERS.
        // SAFETY: Null options pointer is handled safely and `on_send` matches the callback ABI.
        unsafe { send_custom_invite(0, std::ptr::null(), 1, on_send as *const () as usize) };
        super::super::run_later();
        assert_eq!(SEND_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);

        let dummy = 0usize;
        let overflow = SendCustomInviteOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            TargetUserIds: &dummy,
            TargetUserIdsCount: u32::MAX,
        };
        // SAFETY: `overflow` count is rejected by `read_unaligned_vec` without reading out of bounds.
        unsafe { send_custom_invite(0, &overflow, 2, on_send as *const () as usize) };
        super::super::run_later();
        assert_eq!(SEND_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);

        // Request-to-join predicates and null/valid accept & reject.
        assert!(is_request(RTJ) && !is_response(RTJ));
        assert!(is_response(RTJ_ACCEPT) && is_response(RTJ_REJECT) && !is_request(RTJ_ACCEPT));
        // SAFETY: `disable_request_to_join` ignores both arguments.
        assert_eq!(unsafe { disable_request_to_join(0, 0) }, SUCCESS);
        assert!(crate::eos::lock_sdk(&S, "eos.custominvites.s").rtj_disabled);

        // SAFETY: Null options pointer is handled safely and `on_rtj` matches the callback ABI.
        unsafe { accept_request_to_join(0, std::ptr::null(), 3, on_rtj as *const () as usize) };
        super::super::run_later();
        assert_eq!(RTJ_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);

        let valid_target = LocalTargetOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            TargetUserId: ids::puid(PeerId([0x62; 16])),
        };
        // SAFETY: `valid_target` is a valid stack struct and `on_rtj` matches the callback ABI.
        unsafe { accept_request_to_join(0, &valid_target, 4, on_rtj as *const () as usize) };
        super::super::run_later();
        assert_eq!(RTJ_RES.load(Ordering::SeqCst), SUCCESS);
        // SAFETY: `valid_target` is a valid stack struct and `on_rtj` matches the callback ABI.
        unsafe { reject_request_to_join(0, &valid_target, 5, on_rtj as *const () as usize) };
        super::super::run_later();
        assert_eq!(RTJ_RES.load(Ordering::SeqCst), SUCCESS);
        crate::eos::lock_sdk(&S, "eos.custominvites.s").rtj_disabled = prev_rtj;
    }
}
