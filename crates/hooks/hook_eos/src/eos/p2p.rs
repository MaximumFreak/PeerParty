//! EOS P2P on the LAN core's channels. A connection is (remote user, socket name); it
//! opens once both sides agree, and the notifications fire as EOS fires them: a request
//! when the peer asks first, established when both agree, closed when either side or
//! the network ends it.

use peerparty_core::sync::traced::Mutex;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use peerparty_core::{CloseReason, Event, Lan, SendResult};

use super::abi::{self, result::*};
use super::ids;
use super::{Kind, add_listener, call, for_each_listener, lan, later, trace};

/// Process-global EOS P2P configuration and NAT query state.
///
/// # Lock ordering
/// `ports` and `queue_limits` are leaf locks, never nested with each other or held across
/// callbacks. `nat_queried` and `relay` are lock-free atomics.
struct P2pState {
    nat_queried: AtomicBool,
    relay: AtomicI32,
    ports: Mutex<(u16, u16)>,
    queue_limits: Mutex<(u64, u64)>,
}

impl P2pState {
    const fn new() -> Self {
        Self {
            nat_queried: AtomicBool::new(false),
            relay: AtomicI32::new(1),
            ports: Mutex::new("eos.p2p.ports", (7777, 99)),
            queue_limits: Mutex::new("eos.p2p.queue_limits", (0, 0)),
        }
    }
}

static STATE: P2pState = P2pState::new();

pub fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_P2P_SendPacket" => send_packet as *const () as usize,
        "EOS_P2P_ReceivePacket" => receive_packet as *const () as usize,
        "EOS_P2P_GetNextReceivedPacketSize" => next_packet_size as *const () as usize,
        "EOS_P2P_AcceptConnection" => accept_connection as *const () as usize,
        "EOS_P2P_CloseConnection" => close_connection as *const () as usize,
        "EOS_P2P_CloseConnections" => close_connections as *const () as usize,
        "EOS_P2P_AddNotifyPeerConnectionRequest" => notify_request as *const () as usize,
        "EOS_P2P_AddNotifyPeerConnectionEstablished" => notify_established as *const () as usize,
        "EOS_P2P_AddNotifyPeerConnectionClosed" => notify_closed as *const () as usize,
        "EOS_P2P_AddNotifyPeerConnectionInterrupted" => notify_interrupted as *const () as usize,
        "EOS_P2P_AddNotifyIncomingPacketQueueFull" => notify_never as *const () as usize,
        n if n.starts_with("EOS_P2P_RemoveNotify") => remove_notify as *const () as usize,
        "EOS_P2P_QueryNATType" => query_nat as *const () as usize,
        "EOS_P2P_GetNATType" => get_nat as *const () as usize,
        "EOS_P2P_SetRelayControl" => set_relay as *const () as usize,
        "EOS_P2P_GetRelayControl" => get_relay as *const () as usize,
        "EOS_P2P_SetPortRange" => set_ports as *const () as usize,
        "EOS_P2P_GetPortRange" => get_ports as *const () as usize,
        "EOS_P2P_SetPacketQueueSize" => set_queue_size as *const () as usize,
        "EOS_P2P_GetPacketQueueInfo" => queue_info as *const () as usize,
        "EOS_P2P_ClearPacketQueue" => clear_queue as *const () as usize,
        _ => return None,
    })
}

/// A socket name: 1-32 characters before the NUL.
///
/// # Safety
/// If `s` is non-null, it must point to a readable `abi::SocketId`.
unsafe fn socket_name<'a>(s: *const abi::SocketId) -> Option<Cow<'a, str>> {
    if s.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `s` points to a readable `abi::SocketId`.
    let raw = unsafe { &(*s).SocketName };
    let end = raw.iter().position(|&b| b == 0)?;
    if end == 0 {
        return None;
    }
    let slice = raw.get(..end)?;
    Some(match std::str::from_utf8(slice) {
        Ok(valid) => Cow::Borrowed(valid),
        Err(_) => String::from_utf8_lossy(slice),
    })
}

fn socket_id(name: &str) -> abi::SocketId {
    let mut s = abi::SocketId {
        ApiVersion: abi::P2P_SOCKETID_API,
        SocketName: [0; abi::SOCKET_NAME_SIZE],
    };
    crate::sys::ffi::copy_cstr_slice(&mut s.SocketName, name);
    s
}

fn is_me(local: usize) -> bool {
    let Some(l) = lan() else {
        return false;
    };
    if local == 0 {
        return false;
    }
    let me = l.me();
    thread_local! {
        static LAST_ME: std::cell::Cell<Option<(peerparty_core::PeerId, usize)>> =
            const { std::cell::Cell::new(None) };
    }
    if LAST_ME.with(|slot| slot.get() == Some((me, local))) {
        return true;
    }
    if ids::peer_of_puid(local) == Some(me) {
        LAST_ME.with(|slot| slot.set(Some((me, local))));
        true
    } else {
        false
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_packet(_h: usize, o: *const abi::SendPacketOptions) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is non-null and points to an EOS `SendPacketOptions` struct (v1 fields).
        let (api_version, local_user, remote_user, socket_ptr, channel, data_len, data_ptr, allow_delayed) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).LocalUserId).read(),
                std::ptr::addr_of!((*o).RemoteUserId).read(),
                std::ptr::addr_of!((*o).SocketId).read(),
                std::ptr::addr_of!((*o).Channel).read(),
                std::ptr::addr_of!((*o).DataLengthBytes).read(),
                std::ptr::addr_of!((*o).Data).read(),
                std::ptr::addr_of!((*o).bAllowDelayedDelivery).read(),
            )
        };
        // SAFETY: `socket_ptr` comes from the game-supplied `SendPacketOptions`.
        let Some(socket) = (unsafe { socket_name(socket_ptr) }) else {
            return INVALID_PARAMETERS;
        };
        if data_len > 0 && data_ptr.is_null() {
            return INVALID_PARAMETERS;
        }
        let (remote, local) = ids::peer_pair(ids::Kind::Product, remote_user, local_user);
        let Some(remote) = remote else {
            return INVALID_USER;
        };
        if local != Some(lan.me()) {
            return INVALID_USER;
        }
        if data_len > abi::P2P_MAX_PACKET_SIZE {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `data_ptr` is non-null when `data_len > 0` and bounded by `P2P_MAX_PACKET_SIZE`.
        let Some(data) = (unsafe {
            crate::sys::ffi::bounded_bytes(data_ptr, data_len as usize, abi::P2P_MAX_PACKET_SIZE as usize)
        }) else {
            return INVALID_PARAMETERS;
        };
        // A game from before the reliability field never asked to lose packets.
        let reliable = api_version < abi::SENDPACKET_RELIABILITY
            // SAFETY: `api_version >= SENDPACKET_RELIABILITY` guarantees `Reliability` is present.
            || unsafe { std::ptr::addr_of!((*o).Reliability).read() } != 0;
        let auto_accept = api_version < abi::SENDPACKET_DISABLE_AUTO_ACCEPT
            // SAFETY: `api_version >= SENDPACKET_DISABLE_AUTO_ACCEPT` guarantees the field is present.
            || unsafe { std::ptr::addr_of!((*o).bDisableAutoAcceptConnection).read() } == 0;
        let r = lan.send(
            remote,
            &socket,
            channel,
            data,
            peerparty_core::SendOpts {
                reliable,
                allow_delayed: allow_delayed != 0,
                auto_accept,
            },
        );
        trace("EOS_P2P_SendPacket", || {
            format!("{remote} {socket}/{} {}B {r:?}", channel, data.len())
        });
        match r {
            SendResult::NoChannel => NO_CONNECTION,
            _ => SUCCESS,
        }
    }
}

/// Reads an optional `RequestedChannel` pointer gated by `version >= cutoff`.
///
/// # Safety
/// When `version >= cutoff`, `field` must be valid to read a `*const u8`, and if that
/// inner pointer is non-null it must point to a readable `u8`.
unsafe fn requested_channel(version: i32, cutoff: i32, field: *const *const u8) -> Option<u8> {
    if version < cutoff {
        return None;
    }
    // SAFETY: `version >= cutoff` guarantees `field` is within the caller's struct.
    let p = unsafe { field.read() };
    // SAFETY: Non-null `p` points to a caller-supplied `u8` channel value.
    (!p.is_null()).then(|| unsafe { *p })
}

fn cached_puid(peer: peerparty_core::PeerId) -> usize {
    thread_local! {
        static LAST_PEER: std::cell::Cell<Option<(peerparty_core::PeerId, usize)>> =
            const { std::cell::Cell::new(None) };
    }
    LAST_PEER.with(|slot| {
        if let Some((cached_peer, puid)) = slot.get()
            && cached_peer == peer
        {
            return puid;
        }
        let puid = ids::puid(peer);
        slot.set(Some((peer, puid)));
        puid
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn receive_packet(
        _h: usize,
        o: *const abi::ReceivePacketOptions,
        out_peer: *mut usize,
        out_socket: *mut abi::SocketId,
        out_channel: *mut u8,
        out_data: *mut u8,
        out_bytes: *mut u32,
    ) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null()
            || out_peer.is_null()
            || out_socket.is_null()
            || out_channel.is_null()
            || out_bytes.is_null()
        {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is non-null and points to an EOS `ReceivePacketOptions` struct.
        let (api_version, local_user, max_data_size) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).LocalUserId).read(),
                std::ptr::addr_of!((*o).MaxDataSizeBytes).read(),
            )
        };
        if !is_me(local_user) {
            return INVALID_USER;
        }
        if max_data_size > 0 && out_data.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is non-null; `requested_channel` checks `api_version` before reading the field.
        let channel = unsafe {
            requested_channel(
                api_version,
                abi::RECEIVEPACKET_REQUESTED_CHANNEL,
                std::ptr::addr_of!((*o).RequestedChannel),
            )
        };
        let Some(p) = lan.receive_where(channel, is_eos_socket) else {
            return NOT_FOUND;
        };
        // A short buffer truncates; the packet is consumed either way.
        let n = p.data.len().min(max_data_size as usize);
        let peer_puid = cached_puid(p.peer);
        // SAFETY: All output pointers were checked non-null above, and `n <= max_data_size`.
        unsafe {
            *out_peer = peer_puid;
            out_socket.write(socket_id(&p.socket));
            *out_channel = p.channel;
            if n > 0 && !out_data.is_null() {
                std::ptr::copy_nonoverlapping(p.data.as_ptr(), out_data, n);
            }
            *out_bytes = n as u32;
        }
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn next_packet_size(
        _h: usize,
        o: *const abi::PacketSizeOptions,
        out: *mut u32,
    ) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null() || out.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is non-null and points to an EOS `PacketSizeOptions` struct.
        let (api_version, local_user) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).LocalUserId).read(),
            )
        };
        if !is_me(local_user) {
            return INVALID_USER;
        }
        // SAFETY: `o` is non-null; `requested_channel` checks `api_version` before reading the field.
        let channel = unsafe {
            requested_channel(
                api_version,
                abi::PACKETSIZE_REQUESTED_CHANNEL,
                std::ptr::addr_of!((*o).RequestedChannel),
            )
        };
        match lan.next_packet_size_where(channel, is_eos_socket) {
            Some(n) => {
                // SAFETY: `out` was checked non-null above.
                unsafe { *out = n as u32 };
                SUCCESS
            }
            None => NOT_FOUND,
        }
    }
}

/// EOS socket names are alphanumeric; other front ends' sockets have a ':' in them.
fn is_eos_socket(name: &str) -> bool {
    !name.contains(':')
}

/// Parses an optional `abi::SocketId` pointer, returning `Ok(None)` for null and
/// `Err(INVALID_PARAMETERS)` for a non-null but malformed socket name.
///
/// # Safety
/// If `s` is non-null, it must point to a readable `abi::SocketId`.
unsafe fn optional_socket<'a>(s: *const abi::SocketId) -> Result<Option<Cow<'a, str>>, i32> {
    if s.is_null() {
        return Ok(None);
    }
    // SAFETY: Caller guarantees non-null `s` points to a readable `abi::SocketId`.
    unsafe { socket_name(s) }
        .map(Some)
        .ok_or(INVALID_PARAMETERS)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn accept_connection(_h: usize, o: *const abi::PeerSocketOptions) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        // SAFETY: `o` was checked non-null above.
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).RemoteUserId }) else {
            return INVALID_USER;
        };
        // SAFETY: `o` was checked non-null above; `socket_name` handles null `SocketId`.
        let Some(socket) = (unsafe { socket_name((*o).SocketId) }) else {
            return INVALID_PARAMETERS;
        };
        trace("EOS_P2P_AcceptConnection", || format!("{peer} {socket}"));
        lan.accept(peer, &socket);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn close_connection(_h: usize, o: *const abi::PeerSocketOptions) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        // SAFETY: `o` was checked non-null above.
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).RemoteUserId }) else {
            return INVALID_USER;
        };
        // SAFETY: `o` was checked non-null above; `optional_socket` handles null `SocketId`.
        let Ok(socket) = (unsafe { optional_socket((*o).SocketId) }) else {
            return INVALID_PARAMETERS;
        };
        lan.close(peer, socket.as_deref());
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn close_connections(_h: usize, o: *const abi::LocalSocketOptions) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        // SAFETY: `o` was checked non-null above; `socket_name` handles null `SocketId`.
        let Some(socket) = (unsafe { socket_name((*o).SocketId) }) else {
            return INVALID_PARAMETERS;
        };
        lan.close_socket(&socket);
        SUCCESS
    }
}

/// Registers a P2P notification listener optionally filtered by `o.SocketId`.
///
/// # Safety
/// If `o` is non-null, it must point to a readable `abi::LocalSocketOptions`.
unsafe fn notify(kind: Kind, o: *const abi::LocalSocketOptions, cd: usize, f: usize) -> u64 {
    let socket = if o.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees non-null `o` points to a readable `LocalSocketOptions`.
        let Ok(socket) = (unsafe { optional_socket((*o).SocketId) }) else {
            return 0;
        };
        socket
    };
    add_listener(kind, f, cd, socket.map(Cow::into_owned))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_request(
        _h: usize,
        o: *const abi::LocalSocketOptions,
        cd: usize,
        f: usize,
    ) -> u64 {
        // SAFETY: `o` is forwarded from the EOS caller to `notify`.
        unsafe { notify(Kind::P2PRequest, o, cd, f) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_established(
        _h: usize,
        o: *const abi::LocalSocketOptions,
        cd: usize,
        f: usize,
    ) -> u64 {
        // SAFETY: `o` is forwarded from the EOS caller to `notify`.
        unsafe { notify(Kind::P2PEstablished, o, cd, f) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_closed(
        _h: usize,
        o: *const abi::LocalSocketOptions,
        cd: usize,
        f: usize,
    ) -> u64 {
        // SAFETY: `o` is forwarded from the EOS caller to `notify`.
        unsafe { notify(Kind::P2PClosed, o, cd, f) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_interrupted(
        _h: usize,
        o: *const abi::LocalSocketOptions,
        cd: usize,
        f: usize,
    ) -> u64 {
        // SAFETY: `o` is forwarded from the EOS caller to `notify`.
        unsafe { notify(Kind::P2PInterrupted, o, cd, f) }
    }
}

super::shared_handles::eos_notify_pair! {
    remove: remove_notify;
    notify_never => Kind::Never,
}

crate::sys::ffi::ffi_fn! {
    /// A LAN peer is always reached directly.
    unsafe extern "system" fn query_nat(_h: usize, _o: usize, cd: usize, cb: usize) {
        STATE.nat_queried.store(true, Ordering::Relaxed);
        later(move || {
            let info = abi::NatTypeInfo {
                ResultCode: SUCCESS,
                ClientData: cd,
                // EOS_NAT_Open
                NATType: 1,
            };
            // SAFETY: `cb` is the game-supplied completion callback and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_nat(_h: usize, _o: usize, out: *mut i32) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        if !STATE.nat_queried.load(Ordering::Relaxed) {
            return NOT_FOUND;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 1 };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_relay(_h: usize, o: *const abi::I32Options) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        STATE.relay.store(unsafe { (*o).Value }, Ordering::Relaxed);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_relay(_h: usize, _o: usize, out: *mut i32) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = STATE.relay.load(Ordering::Relaxed) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_ports(_h: usize, o: *const abi::PortRangeOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        *super::lock_sdk(&STATE.ports, "eos.p2p.ports") = unsafe { ((*o).Port, (*o).MaxAdditionalPortsToTry) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_ports(_h: usize, _o: usize, port: *mut u16, extra: *mut u16) -> i32 {
        if port.is_null() || extra.is_null() {
            return INVALID_PARAMETERS;
        }
        let (p, n) = *super::lock_sdk(&STATE.ports, "eos.p2p.ports");
        // SAFETY: Both `port` and `extra` were checked non-null above.
        unsafe {
            *port = p;
            *extra = n;
        }
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_queue_size(_h: usize, o: *const abi::PacketQueueSizeOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        *super::lock_sdk(&STATE.queue_limits, "eos.p2p.queue_limits") = unsafe {
            (
                (*o).IncomingPacketQueueMaxSizeBytes,
                (*o).OutgoingPacketQueueMaxSizeBytes,
            )
        };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn queue_info(_h: usize, _o: usize, out: *mut abi::PacketQueueInfo) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        let (count, bytes) = lan().map_or((0, 0), |l| l.inbox_size());
        let (max_in, max_out) = *super::lock_sdk(&STATE.queue_limits, "eos.p2p.queue_limits");
        // SAFETY: `out` was checked non-null above.
        unsafe {
            out.write(abi::PacketQueueInfo {
                IncomingPacketQueueMaxSizeBytes: max_in,
                IncomingPacketQueueCurrentSizeBytes: bytes,
                IncomingPacketQueueCurrentPacketCount: count,
                OutgoingPacketQueueMaxSizeBytes: max_out,
                OutgoingPacketQueueCurrentSizeBytes: 0,
                OutgoingPacketQueueCurrentPacketCount: 0,
            });
        };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn clear_queue(_h: usize, o: *const abi::PeerSocketOptions) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        // SAFETY: `o` was checked non-null above.
        let remote = unsafe { (*o).RemoteUserId };
        let peer = if remote == 0 {
            None
        } else {
            let Some(p) = ids::peer_of_puid(remote) else {
                return INVALID_USER;
            };
            Some(p)
        };
        // SAFETY: `o` was checked non-null above; `optional_socket` handles null `SocketId`.
        let Ok(socket) = (unsafe { optional_socket((*o).SocketId) }) else {
            return INVALID_PARAMETERS;
        };
        lan.clear(peer, socket.as_deref());
        SUCCESS
    }
}

pub fn on_event(lan: &Lan, ev: &Event) {
    match ev {
        Event::ChanRequest { socket, .. }
        | Event::ChanOpen { socket, .. }
        | Event::ChanClosed { socket, .. }
            if !is_eos_socket(socket) => {}
        Event::ChanRequest { peer, socket } => {
            trace("P2P request", || format!("{peer} {socket}"));
            let local = ids::puid(lan.me());
            let remote = ids::puid(*peer);
            let sid = socket_id(socket);
            for_each_listener(Kind::P2PRequest, Some(socket), |f, cd| {
                let info = abi::ConnectionInfo {
                    ClientData: cd,
                    LocalUserId: local,
                    RemoteUserId: remote,
                    SocketId: &sid,
                };
                // SAFETY: `f` is a registered `P2PRequest` callback and `info` lives for the call.
                unsafe { call(f, &info) };
            });
        }
        Event::ChanOpen { peer, socket } => {
            trace("P2P established", || format!("{peer} {socket}"));
            let local = ids::puid(lan.me());
            let remote = ids::puid(*peer);
            let sid = socket_id(socket);
            for_each_listener(Kind::P2PEstablished, Some(socket), |f, cd| {
                let info = abi::ConnectionEstablishedInfo {
                    ClientData: cd,
                    LocalUserId: local,
                    RemoteUserId: remote,
                    SocketId: &sid,
                    // EOS_CET_NewConnection, EOS_NCT_DirectConnection
                    ConnectionType: 0,
                    NetworkType: 1,
                };
                // SAFETY: `f` is a registered `P2PEstablished` callback and `info` lives for the call.
                unsafe { call(f, &info) };
            });
        }
        Event::ChanClosed {
            peer,
            socket,
            reason,
        } => {
            trace("P2P closed", || format!("{peer} {socket} {reason:?}"));
            let local = ids::puid(lan.me());
            let remote = ids::puid(*peer);
            let sid = socket_id(socket);
            if *reason == CloseReason::Lost {
                for_each_listener(Kind::P2PInterrupted, Some(socket), |f, cd| {
                    let info = abi::ConnectionInfo {
                        ClientData: cd,
                        LocalUserId: local,
                        RemoteUserId: remote,
                        SocketId: &sid,
                    };
                    // SAFETY: `f` is a registered `P2PInterrupted` callback and `info` lives for the call.
                    unsafe { call(f, &info) };
                });
            }
            let code = match reason {
                CloseReason::ByLocal => 1,
                CloseReason::ByPeer => 2,
                CloseReason::Lost => 3,
            };
            for_each_listener(Kind::P2PClosed, Some(socket), |f, cd| {
                let info = abi::ConnectionClosedInfo {
                    ClientData: cd,
                    LocalUserId: local,
                    RemoteUserId: remote,
                    SocketId: &sid,
                    Reason: code,
                };
                // SAFETY: `f` is a registered `P2PClosed` callback and `info` lives for the call.
                unsafe { call(f, &info) };
            });
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "p2p_tests.rs"]
mod tests;
