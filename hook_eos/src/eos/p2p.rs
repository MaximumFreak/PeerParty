//! EOS P2P on the LAN core's channels. A connection is (remote user, socket name); it
//! opens once both sides agree, and the notifications fire as EOS fires them: a request
//! when the peer asks first, established when both agree, closed when either side or
//! the network ends it.

use peerparty_core::sync::traced::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use peerparty_core::{CloseReason, Event, Lan, SendResult};

use super::abi::{self, result::*};
use super::ids;
use super::{Kind, add_listener, call, for_each_listener, lan, later, remove_listener, trace};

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
unsafe fn socket_name(s: *const abi::SocketId) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let raw = unsafe { &(*s).SocketName };
    let end = raw.iter().position(|&b| b == 0)?;
    (end > 0).then(|| String::from_utf8_lossy(&raw[..end]).into_owned())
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
    lan().is_some_and(|l| ids::peer_of_puid(local) == Some(l.me()))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_packet(_h: usize, o: *const abi::SendPacketOptions) -> i32 {
        let Some(lan) = lan() else {
            return NO_CONNECTION;
        };
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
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
        let Some(socket) = (unsafe { socket_name(socket_ptr) }) else {
            return INVALID_PARAMETERS;
        };
        if data_len > 0 && data_ptr.is_null() {
            return INVALID_PARAMETERS;
        }
        let Some(remote) = ids::peer_of_puid(remote_user) else {
            return INVALID_USER;
        };
        if !is_me(local_user) {
            return INVALID_USER;
        }
        if data_len > abi::P2P_MAX_PACKET_SIZE {
            return LIMIT_EXCEEDED;
        }
        let Some(data) = (unsafe {
            crate::sys::ffi::bounded_bytes(data_ptr, data_len as usize, abi::P2P_MAX_PACKET_SIZE as usize)
        }) else {
            return INVALID_PARAMETERS;
        };
        // A game from before the reliability field never asked to lose packets.
        let reliable = api_version < abi::SENDPACKET_RELIABILITY
            || unsafe { std::ptr::addr_of!((*o).Reliability).read() } != 0;
        let auto_accept = api_version < abi::SENDPACKET_DISABLE_AUTO_ACCEPT
            || unsafe { std::ptr::addr_of!((*o).bDisableAutoAcceptConnection).read() } == 0;
        let r = lan.send(
            remote,
            &socket,
            channel,
            data,
            reliable,
            allow_delayed != 0,
            auto_accept,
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

unsafe fn requested_channel(version: i32, cutoff: i32, field: *const *const u8) -> Option<u8> {
    if version < cutoff {
        return None;
    }
    let p = unsafe { field.read() };
    (!p.is_null()).then(|| unsafe { *p })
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
        unsafe {
            *out_peer = ids::puid(p.peer);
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
        let (api_version, local_user) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).LocalUserId).read(),
            )
        };
        if !is_me(local_user) {
            return INVALID_USER;
        }
        let channel = unsafe {
            requested_channel(
                api_version,
                abi::PACKETSIZE_REQUESTED_CHANNEL,
                std::ptr::addr_of!((*o).RequestedChannel),
            )
        };
        match lan.next_packet_size_where(channel, is_eos_socket) {
            Some(n) => {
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

unsafe fn optional_socket(s: *const abi::SocketId) -> Result<Option<String>, i32> {
    if s.is_null() {
        return Ok(None);
    }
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
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).RemoteUserId }) else {
            return INVALID_USER;
        };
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
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).RemoteUserId }) else {
            return INVALID_USER;
        };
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
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        let Some(socket) = (unsafe { socket_name((*o).SocketId) }) else {
            return INVALID_PARAMETERS;
        };
        lan.close_socket(&socket);
        SUCCESS
    }
}

unsafe fn notify(kind: Kind, o: *const abi::LocalSocketOptions, cd: usize, f: usize) -> u64 {
    let socket = if o.is_null() {
        None
    } else {
        let Ok(socket) = (unsafe { optional_socket((*o).SocketId) }) else {
            return 0;
        };
        socket
    };
    add_listener(kind, f, cd, socket)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_request(
        _h: usize,
        o: *const abi::LocalSocketOptions,
        cd: usize,
        f: usize,
    ) -> u64 {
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
        unsafe { notify(Kind::P2PInterrupted, o, cd, f) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_never(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
        add_listener(Kind::Never, f, cd, None)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn remove_notify(_h: usize, id: u64) {
        remove_listener(id);
    }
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
        unsafe { *out = 1 };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_relay(_h: usize, o: *const abi::I32Options) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        STATE.relay.store(unsafe { (*o).Value }, Ordering::Relaxed);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_relay(_h: usize, _o: usize, out: *mut i32) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = STATE.relay.load(Ordering::Relaxed) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_ports(_h: usize, o: *const abi::PortRangeOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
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
        unsafe {
            out.write(abi::PacketQueueInfo {
                IncomingPacketQueueMaxSizeBytes: max_in,
                IncomingPacketQueueCurrentSizeBytes: bytes,
                IncomingPacketQueueCurrentPacketCount: count,
                OutgoingPacketQueueMaxSizeBytes: max_out,
                OutgoingPacketQueueCurrentSizeBytes: 0,
                OutgoingPacketQueueCurrentPacketCount: 0,
            })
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
        if !is_me(unsafe { (*o).LocalUserId }) {
            return INVALID_USER;
        }
        let remote = unsafe { (*o).RemoteUserId };
        let peer = if remote == 0 {
            None
        } else {
            let Some(p) = ids::peer_of_puid(remote) else {
                return INVALID_USER;
            };
            Some(p)
        };
        let Ok(socket) = (unsafe { optional_socket((*o).SocketId) }) else {
            return INVALID_PARAMETERS;
        };
        lan.clear(peer, socket.as_deref());
        SUCCESS
    }
}

pub fn on_event(lan: &Lan, ev: &Event) {
    let local = ids::puid(lan.me());
    match ev {
        Event::ChanRequest { socket, .. }
        | Event::ChanOpen { socket, .. }
        | Event::ChanClosed { socket, .. }
            if !is_eos_socket(socket) => {}
        Event::ChanRequest { peer, socket } => {
            trace("P2P request", || format!("{peer} {socket}"));
            let sid = socket_id(socket);
            for_each_listener(Kind::P2PRequest, Some(socket), |f, cd| {
                let info = abi::ConnectionInfo {
                    ClientData: cd,
                    LocalUserId: local,
                    RemoteUserId: ids::puid(*peer),
                    SocketId: &sid,
                };
                unsafe { call(f, &info) };
            });
        }
        Event::ChanOpen { peer, socket } => {
            trace("P2P established", || format!("{peer} {socket}"));
            let sid = socket_id(socket);
            for_each_listener(Kind::P2PEstablished, Some(socket), |f, cd| {
                let info = abi::ConnectionEstablishedInfo {
                    ClientData: cd,
                    LocalUserId: local,
                    RemoteUserId: ids::puid(*peer),
                    SocketId: &sid,
                    // EOS_CET_NewConnection, EOS_NCT_DirectConnection
                    ConnectionType: 0,
                    NetworkType: 1,
                };
                unsafe { call(f, &info) };
            });
        }
        Event::ChanClosed {
            peer,
            socket,
            reason,
        } => {
            trace("P2P closed", || format!("{peer} {socket} {reason:?}"));
            let sid = socket_id(socket);
            if *reason == CloseReason::Lost {
                for_each_listener(Kind::P2PInterrupted, Some(socket), |f, cd| {
                    let info = abi::ConnectionInfo {
                        ClientData: cd,
                        LocalUserId: local,
                        RemoteUserId: ids::puid(*peer),
                        SocketId: &sid,
                    };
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
                    RemoteUserId: ids::puid(*peer),
                    SocketId: &sid,
                    Reason: code,
                };
                unsafe { call(f, &info) };
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_core::PeerId;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn resolve_covers_p2p_exports_and_rejects_unknown() {
        for name in [
            "EOS_P2P_SendPacket",
            "EOS_P2P_ReceivePacket",
            "EOS_P2P_GetNextReceivedPacketSize",
            "EOS_P2P_AcceptConnection",
            "EOS_P2P_CloseConnection",
            "EOS_P2P_CloseConnections",
            "EOS_P2P_AddNotifyPeerConnectionRequest",
            "EOS_P2P_AddNotifyPeerConnectionEstablished",
            "EOS_P2P_AddNotifyPeerConnectionClosed",
            "EOS_P2P_AddNotifyPeerConnectionInterrupted",
            "EOS_P2P_AddNotifyIncomingPacketQueueFull",
            "EOS_P2P_RemoveNotifyPeerConnectionClosed",
            "EOS_P2P_QueryNATType",
            "EOS_P2P_GetNATType",
            "EOS_P2P_SetRelayControl",
            "EOS_P2P_GetRelayControl",
            "EOS_P2P_SetPortRange",
            "EOS_P2P_GetPortRange",
            "EOS_P2P_SetPacketQueueSize",
            "EOS_P2P_GetPacketQueueInfo",
            "EOS_P2P_ClearPacketQueue",
        ] {
            assert!(resolve(name).is_some(), "missing {name}");
        }
        assert!(resolve("EOS_P2P_Unknown").is_none());
    }

    #[test]
    fn socket_name_and_socket_id_enforce_nul_and_max_length() {
        assert_eq!(unsafe { socket_name(std::ptr::null()) }, None);

        let empty = abi::SocketId {
            ApiVersion: 1,
            SocketName: [0; abi::SOCKET_NAME_SIZE],
        };
        assert_eq!(unsafe { socket_name(&empty) }, None);

        // Unterminated 33-byte array must be rejected safely.
        let unterminated = abi::SocketId {
            ApiVersion: 1,
            SocketName: [b'A'; abi::SOCKET_NAME_SIZE],
        };
        assert_eq!(unsafe { socket_name(&unterminated) }, None);

        // 32-char name fits with trailing NUL.
        let max_name = "a".repeat(32);
        let sid = socket_id(&max_name);
        assert_eq!(sid.ApiVersion, abi::P2P_SOCKETID_API);
        assert_eq!(sid.SocketName[32], 0);
        assert_eq!(
            unsafe { socket_name(&sid) }.as_deref(),
            Some(max_name.as_str())
        );

        // Overlong name truncates cleanly to 32 bytes + NUL.
        let long_sid = socket_id(&"z".repeat(60));
        assert_eq!(long_sid.SocketName[32], 0);
        assert_eq!(
            unsafe { socket_name(&long_sid) }.as_deref(),
            Some("z".repeat(32).as_str())
        );
    }

    #[test]
    fn optional_socket_and_is_eos_socket_and_requested_channel() {
        assert_eq!(unsafe { optional_socket(std::ptr::null()) }, Ok(None));
        let valid = socket_id("GameSock");
        assert_eq!(
            unsafe { optional_socket(&valid) },
            Ok(Some("GameSock".into()))
        );
        let empty = abi::SocketId {
            ApiVersion: 1,
            SocketName: [0; abi::SOCKET_NAME_SIZE],
        };
        assert_eq!(unsafe { optional_socket(&empty) }, Err(INVALID_PARAMETERS));

        assert!(is_eos_socket("GameSock"));
        assert!(!is_eos_socket("steam:123"));
        assert!(!is_eos_socket("voice:room"));

        // Version below cutoff ignores pointer entirely (even a sentinel non-null address).
        let bogus_ptr: *const u8 = 0x10 as *const u8;
        assert_eq!(unsafe { requested_channel(1, 2, &bogus_ptr) }, None);
        let null_ptr: *const u8 = std::ptr::null();
        assert_eq!(unsafe { requested_channel(2, 2, &null_ptr) }, None);
        let ch: u8 = 7;
        let ch_ptr: *const u8 = &ch;
        assert_eq!(unsafe { requested_channel(2, 2, &ch_ptr) }, Some(7));
    }

    #[test]
    fn nat_relay_ports_and_queue_settings_round_trip_and_guard_nulls() {
        let _guard = super::super::test_lock();
        // Relay control.
        assert_eq!(
            unsafe { set_relay(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { get_relay(0, 0, std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        let relay_in = abi::I32Options {
            ApiVersion: 1,
            Value: 2,
        };
        let mut relay_out = 0;
        assert_eq!(unsafe { set_relay(0, &relay_in) }, SUCCESS);
        assert_eq!(unsafe { get_relay(0, 0, &mut relay_out) }, SUCCESS);
        assert_eq!(relay_out, 2);

        // Port range.
        assert_eq!(
            unsafe { set_ports(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        let mut port = 0u16;
        let mut extra = 0u16;
        assert_eq!(
            unsafe { get_ports(0, 0, std::ptr::null_mut(), &mut extra) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { get_ports(0, 0, &mut port, std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        let ports_in = abi::PortRangeOptions {
            ApiVersion: 1,
            Port: 8888,
            MaxAdditionalPortsToTry: 12,
        };
        assert_eq!(unsafe { set_ports(0, &ports_in) }, SUCCESS);
        assert_eq!(unsafe { get_ports(0, 0, &mut port, &mut extra) }, SUCCESS);
        assert_eq!((port, extra), (8888, 12));

        // Queue limits and info.
        assert_eq!(
            unsafe { set_queue_size(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { queue_info(0, 0, std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        let q_in = abi::PacketQueueSizeOptions {
            ApiVersion: 1,
            IncomingPacketQueueMaxSizeBytes: 65_536,
            OutgoingPacketQueueMaxSizeBytes: 32_768,
        };
        assert_eq!(unsafe { set_queue_size(0, &q_in) }, SUCCESS);
        let mut info = abi::PacketQueueInfo {
            IncomingPacketQueueMaxSizeBytes: 0,
            IncomingPacketQueueCurrentSizeBytes: 99,
            IncomingPacketQueueCurrentPacketCount: 99,
            OutgoingPacketQueueMaxSizeBytes: 0,
            OutgoingPacketQueueCurrentSizeBytes: 99,
            OutgoingPacketQueueCurrentPacketCount: 99,
        };
        assert_eq!(unsafe { queue_info(0, 0, &mut info) }, SUCCESS);
        assert_eq!(info.IncomingPacketQueueMaxSizeBytes, 65_536);
        assert_eq!(info.OutgoingPacketQueueMaxSizeBytes, 32_768);

        // NAT query and get.
        assert_eq!(
            unsafe { get_nat(0, 0, std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        static NAT_RES: AtomicI32 = AtomicI32::new(-1);
        static NAT_TYPE: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_nat(info: *const abi::NatTypeInfo) {
            let info = unsafe { &*info };
            NAT_RES.store(info.ResultCode, Ordering::SeqCst);
            NAT_TYPE.store(info.NATType, Ordering::SeqCst);
        }
        unsafe { query_nat(0, 0, 0x55, on_nat as *const () as usize) };
        super::super::run_later();
        assert_eq!(NAT_RES.load(Ordering::SeqCst), SUCCESS);
        assert_eq!(NAT_TYPE.load(Ordering::SeqCst), 1);
        let mut nat = 0;
        assert_eq!(unsafe { get_nat(0, 0, &mut nat) }, SUCCESS);
        assert_eq!(nat, 1);
    }

    #[test]
    fn ffi_entry_points_return_no_connection_without_lan() {
        assert_eq!(unsafe { send_packet(0, std::ptr::null()) }, NO_CONNECTION);
        assert_eq!(
            unsafe {
                receive_packet(
                    0,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            NO_CONNECTION
        );
        assert_eq!(
            unsafe { next_packet_size(0, std::ptr::null(), std::ptr::null_mut()) },
            NO_CONNECTION
        );
        assert_eq!(
            unsafe { accept_connection(0, std::ptr::null()) },
            NO_CONNECTION
        );
        assert_eq!(
            unsafe { close_connection(0, std::ptr::null()) },
            NO_CONNECTION
        );
        assert_eq!(
            unsafe { close_connections(0, std::ptr::null()) },
            NO_CONNECTION
        );
        assert_eq!(unsafe { clear_queue(0, std::ptr::null()) }, NO_CONNECTION);
    }

    #[test]
    fn on_event_dispatches_p2p_notifications_with_socket_filtering() {
        let _guard = super::super::test_lock();
        let lan = Lan::start(peerparty_core::Options {
            game: format!("test:eos_p2p:{}", std::process::id()),
            identity: peerparty_core::Identity::ephemeral("eos-p2p"),
            discovery_port: peerparty_core::test_ports::claim(1),
            extra_targets: Vec::new(),
            log: |_| {},
            internet: None,
            public: None,
            lan_discovery: false,
            public_voice: None,
        })
        .expect("start lan");

        static REQ_COUNT: AtomicUsize = AtomicUsize::new(0);
        static EST_COUNT: AtomicUsize = AtomicUsize::new(0);
        static INT_COUNT: AtomicUsize = AtomicUsize::new(0);
        static CLOSED_REASON: AtomicI32 = AtomicI32::new(0);
        static CLOSED_COUNT: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn on_req(_: *const abi::ConnectionInfo) {
            REQ_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "system" fn on_est(_: *const abi::ConnectionEstablishedInfo) {
            EST_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "system" fn on_int(_: *const abi::ConnectionInfo) {
            INT_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "system" fn on_closed(info: *const abi::ConnectionClosedInfo) {
            CLOSED_COUNT.fetch_add(1, Ordering::SeqCst);
            CLOSED_REASON.store(unsafe { (*info).Reason }, Ordering::SeqCst);
        }

        let target_sid = socket_id("GameOnly");
        let filter_opts = abi::LocalSocketOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            SocketId: &target_sid,
        };
        let id_req = unsafe { notify_request(0, &filter_opts, 1, on_req as *const () as usize) };
        let id_est =
            unsafe { notify_established(0, std::ptr::null(), 2, on_est as *const () as usize) };
        let id_int =
            unsafe { notify_interrupted(0, std::ptr::null(), 3, on_int as *const () as usize) };
        let id_cls =
            unsafe { notify_closed(0, std::ptr::null(), 4, on_closed as *const () as usize) };

        let peer = PeerId([0x33; 16]);
        // Non-EOS socket (contains ':') is ignored completely.
        on_event(
            &lan,
            &Event::ChanRequest {
                peer,
                socket: "steam:99".into(),
            },
        );
        on_event(
            &lan,
            &Event::ChanOpen {
                peer,
                socket: "steam:99".into(),
            },
        );
        assert_eq!(
            (
                REQ_COUNT.load(Ordering::SeqCst),
                EST_COUNT.load(Ordering::SeqCst)
            ),
            (0, 0)
        );

        // Socket filter on request listener rejects mismatched socket, accepts matching socket.
        on_event(
            &lan,
            &Event::ChanRequest {
                peer,
                socket: "OtherSock".into(),
            },
        );
        assert_eq!(REQ_COUNT.load(Ordering::SeqCst), 0);
        on_event(
            &lan,
            &Event::ChanRequest {
                peer,
                socket: "GameOnly".into(),
            },
        );
        assert_eq!(REQ_COUNT.load(Ordering::SeqCst), 1);

        on_event(
            &lan,
            &Event::ChanOpen {
                peer,
                socket: "GameOnly".into(),
            },
        );
        assert_eq!(EST_COUNT.load(Ordering::SeqCst), 1);

        // CloseReason::ByLocal -> Reason 1, no interrupted event.
        on_event(
            &lan,
            &Event::ChanClosed {
                peer,
                socket: "GameOnly".into(),
                reason: CloseReason::ByLocal,
            },
        );
        assert_eq!(
            (
                CLOSED_COUNT.load(Ordering::SeqCst),
                CLOSED_REASON.load(Ordering::SeqCst),
                INT_COUNT.load(Ordering::SeqCst)
            ),
            (1, 1, 0)
        );

        // CloseReason::ByPeer -> Reason 2, no interrupted event.
        on_event(
            &lan,
            &Event::ChanClosed {
                peer,
                socket: "GameOnly".into(),
                reason: CloseReason::ByPeer,
            },
        );
        assert_eq!(
            (
                CLOSED_COUNT.load(Ordering::SeqCst),
                CLOSED_REASON.load(Ordering::SeqCst),
                INT_COUNT.load(Ordering::SeqCst)
            ),
            (2, 2, 0)
        );

        // CloseReason::Lost -> fires interrupted AND closed with Reason 3.
        on_event(
            &lan,
            &Event::ChanClosed {
                peer,
                socket: "GameOnly".into(),
                reason: CloseReason::Lost,
            },
        );
        assert_eq!(
            (
                CLOSED_COUNT.load(Ordering::SeqCst),
                CLOSED_REASON.load(Ordering::SeqCst),
                INT_COUNT.load(Ordering::SeqCst)
            ),
            (3, 3, 1)
        );

        for id in [id_req, id_est, id_int, id_cls] {
            unsafe { remove_notify(0, id) };
        }
    }

    #[test]
    fn socket_id_truncates_at_utf8_boundary() {
        // 12 * 3 = 36 bytes > 32 max payload -> 10 CJK chars (30 bytes) + NUL.
        let s = socket_id(&"日".repeat(12));
        let end = s.SocketName.iter().position(|&b| b == 0).unwrap();
        assert_eq!(end, 30);
        assert_eq!(
            std::str::from_utf8(&s.SocketName[..end]),
            Ok("日".repeat(10).as_str())
        );
    }

    #[test]
    fn notify_rejects_invalid_non_null_socket_id_instead_of_wildcard() {
        let _guard = super::super::test_lock();
        unsafe extern "system" fn dummy(_info: *const abi::ConnectionInfo) {}
        let cb = dummy as *const () as usize;

        // Empty SocketName must return 0 (EOS_INVALID_NOTIFICATIONID).
        let empty = abi::SocketId {
            ApiVersion: abi::P2P_SOCKETID_API,
            SocketName: [0; abi::SOCKET_NAME_SIZE],
        };
        let opts_empty = abi::LocalSocketOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            SocketId: &empty,
        };
        assert_eq!(unsafe { notify_request(0, &opts_empty, 0, cb) }, 0);

        // Unterminated SocketName must return 0.
        let unterminated = abi::SocketId {
            ApiVersion: abi::P2P_SOCKETID_API,
            SocketName: [b'A'; abi::SOCKET_NAME_SIZE],
        };
        let opts_unterm = abi::LocalSocketOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            SocketId: &unterminated,
        };
        assert_eq!(unsafe { notify_request(0, &opts_unterm, 0, cb) }, 0);

        // Null SocketId registers a valid wildcard listener.
        let opts_wild = abi::LocalSocketOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            SocketId: std::ptr::null(),
        };
        let wild_id = unsafe { notify_request(0, &opts_wild, 0, cb) };
        assert_ne!(wild_id, 0);
        unsafe { remove_notify(0, wild_id) };
    }
}
