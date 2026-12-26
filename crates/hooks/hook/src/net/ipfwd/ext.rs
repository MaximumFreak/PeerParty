use super::addr::{ADDR_MAX, fix_accepted_peer, fix_from, tcp_target};
use super::hooks::{
    Completion, ConnectEx, GetAcceptExSockaddrs, HOOKS, INVALID_SOCKET, WSA_IO_PENDING, WsaRecvMsg,
    WsaSendMsg,
};
use super::pending::{PENDING, Pending, completion_shim, ov_event};
use super::state::STATE;
use super::ws2::{
    ConnectPlan, UdpSend, UdpSendKind, dispatch_udp_send, gather_wsabufs, gather_wsabufs_any,
    plan_connect_with, resolve_udp_own_in_detour,
};
use crate::sys::win::LastErrorGuard;

const SIO_GET_EXTENSION_FUNCTION_POINTER: u32 = 0xC800_0006;

/// WSAID_CONNECTEX, {25a207b9-ddf3-4660-8ee9-76e58c74063e}, as laid out in memory.
const WSAID_CONNECTEX: [u8; 16] = [
    0xb9, 0x07, 0xa2, 0x25, 0xf3, 0xdd, 0x60, 0x46, 0x8e, 0xe9, 0x76, 0xe5, 0x8c, 0x74, 0x06, 0x3e,
];
/// WSAID_WSARECVMSG {f689d7c8-6f1f-436b-8a53-e54fe351c322}, as laid out in memory.
const WSAID_WSARECVMSG: [u8; 16] = [
    0xc8, 0xd7, 0x89, 0xf6, 0x1f, 0x6f, 0x6b, 0x43, 0x8a, 0x53, 0xe5, 0x4f, 0xe3, 0x51, 0xc3, 0x22,
];
/// WSAID_WSASENDMSG {a441e712-754f-43ca-84a7-0dee44cf606d}, as laid out in memory.
const WSAID_WSASENDMSG: [u8; 16] = [
    0x12, 0xe7, 0x41, 0xa4, 0x4f, 0x75, 0xca, 0x43, 0x84, 0xa7, 0x0d, 0xee, 0x44, 0xcf, 0x60, 0x6d,
];
/// WSAID_GETACCEPTEXSOCKADDRS {b5367df2-cbac-11cf-95ca-00805f48a192}, as laid out in memory.
const WSAID_GETACCEPTEXSOCKADDRS: [u8; 16] = [
    0xf2, 0x7d, 0x36, 0xb5, 0xac, 0xcb, 0xcf, 0x11, 0x95, 0xca, 0x00, 0x80, 0x5f, 0x48, 0xa1, 0x92,
];

const WSAMSG_SIZE: usize = if cfg!(target_pointer_width = "64") {
    56
} else {
    28
};

/// WSAMSG's name and namelen (the first two fields).
///
/// # Safety
/// If `msg` is non-null, it must point to a valid readable `WSAMSG` structure.
unsafe fn msg_name(msg: *const u8) -> (*mut u8, *mut i32) {
    if msg.is_null() {
        return (std::ptr::null_mut(), std::ptr::null_mut());
    }
    // SAFETY: Caller guarantees `msg` points to a valid `WSAMSG` when non-null.
    unsafe {
        (
            std::ptr::read_unaligned(msg.cast::<*mut u8>()),
            msg.add(size_of::<usize>()) as *mut i32,
        )
    }
}

/// WSAMSG's lpBuffers and dwBufferCount (offsets 2*ptr and 3*ptr on both x64 and x86).
///
/// # Safety
/// If `msg` is non-null, it must point to a valid readable `WSAMSG` structure.
unsafe fn msg_buffers(msg: *const u8) -> (*const u8, u32) {
    if msg.is_null() {
        return (std::ptr::null(), 0);
    }
    // SAFETY: Caller guarantees `msg` points to a valid `WSAMSG` when non-null.
    let bufs =
        unsafe { std::ptr::read_unaligned(msg.add(2 * size_of::<usize>()).cast::<*const u8>()) };
    // SAFETY: `dwBufferCount` sits at offset `3 * sizeof(usize)` in `WSAMSG`.
    let count = unsafe { std::ptr::read_unaligned(msg.add(3 * size_of::<usize>()).cast::<u32>()) };
    (bufs, count)
}

/// Calls `f` with a stack copy of `WSAMSG` whose `name`/`namelen` point to `addr`/`len`.
///
/// # Safety
/// `msg` must point to a valid readable `WSAMSG` of `WSAMSG_SIZE` bytes.
unsafe fn with_wsamsg_addr<R>(
    msg: *const u8,
    addr: *const u8,
    len: i32,
    f: impl FnOnce(*const u8) -> R,
) -> R {
    let mut copy = [0u8; WSAMSG_SIZE];
    // SAFETY: Caller guarantees `msg` is readable for `WSAMSG_SIZE` bytes; `copy` is a local array of the same size.
    unsafe {
        std::ptr::copy_nonoverlapping(msg, copy.as_mut_ptr(), WSAMSG_SIZE);
        std::ptr::write_unaligned(copy.as_mut_ptr().cast::<*const u8>(), addr);
        std::ptr::write_unaligned(copy.as_mut_ptr().add(size_of::<usize>()).cast::<i32>(), len);
    }
    f(copy.as_ptr())
}

crate::sys::ffi::ffi_fn! {
    /// WSAIoctl hands out ConnectEx: ours goes out instead, so its address is redirected
    /// like connect's.
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_wsaioctl(
        s: usize,
        code: u32,
        inbuf: *const u8,
        inlen: u32,
        outbuf: *mut u8,
        outlen: u32,
        returned: *mut u32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let Some(real) = HOOKS.wsaioctl.get() else {
            return -1;
        };
        PENDING.overlapped_reused(ov as usize);
        // SAFETY: Forwarding original `WSAIoctl` arguments to the hooked real function.
        let r = unsafe {
            real.call(s, code, inbuf, inlen, outbuf, outlen, returned, ov, done)
        };
        if r == 0 && crate::net::vlan::active() && !crate::net::vlan::caller_is_peerparty() {
            let _err = LastErrorGuard::new();
            // SAFETY: `real.call` succeeded so `outbuf` and `returned` hold the Winsock output.
            unsafe { crate::net::vlan::fix_interface_list(code, outbuf, returned) };
        }
        if r == 0
            && code == SIO_GET_EXTENSION_FUNCTION_POINTER
            && !inbuf.is_null()
            && inlen >= 16
            && !outbuf.is_null()
            && outlen as usize >= std::mem::size_of::<usize>()
            // SAFETY: Checked `inbuf` is non-null and `inlen >= 16`.
            && unsafe { std::slice::from_raw_parts(inbuf, 16) } == WSAID_CONNECTEX
        {
            // SAFETY: Checked `outbuf` is non-null and `outlen >= sizeof(usize)`.
            let real = unsafe { std::ptr::read_unaligned(outbuf.cast::<usize>()) };
            // Another provider's ConnectEx (rare: a layered provider on some sockets) is
            // left as it is; ours can only stand in for one.
            if real != 0
                && real != detour_connectex as *const () as usize
                && *HOOKS.real_connectex.get_or_init(|| real) == real
            {
                // SAFETY: Checked `outbuf` is non-null and `outlen >= sizeof(usize)`.
                unsafe {
                    std::ptr::write_unaligned(
                        outbuf.cast::<usize>(),
                        detour_connectex as *const () as usize,
                    )
                };
            }
        }
        // WSARecvMsg, WSASendMsg, and GetAcceptExSockaddrs the same way.
        if r == 0
            && code == SIO_GET_EXTENSION_FUNCTION_POINTER
            && !inbuf.is_null()
            && inlen >= 16
            && !outbuf.is_null()
            && outlen as usize >= size_of::<usize>()
        {
            // SAFETY: Checked `inbuf` is non-null and `inlen >= 16`.
            let id = unsafe { std::slice::from_raw_parts(inbuf, 16) };
            let (slot, ours) = if id == WSAID_WSARECVMSG {
                (&HOOKS.real_recvmsg, detour_recvmsg as *const () as usize)
            } else if id == WSAID_WSASENDMSG {
                (&HOOKS.real_sendmsg, detour_sendmsg as *const () as usize)
            } else if id == WSAID_GETACCEPTEXSOCKADDRS {
                (
                    &HOOKS.real_getacceptexsockaddrs,
                    detour_getacceptexsockaddrs as *const () as usize,
                )
            } else {
                return r;
            };
            // SAFETY: Checked `outbuf` is non-null and `outlen >= sizeof(usize)`.
            let real = unsafe { std::ptr::read_unaligned(outbuf.cast::<usize>()) };
            if real != 0 && real != ours && *slot.get_or_init(|| real) == real {
                // SAFETY: Checked `outbuf` is non-null and `outlen >= sizeof(usize)`.
                unsafe { std::ptr::write_unaligned(outbuf.cast::<usize>(), ours) };
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    unsafe extern "system" fn detour_connectex(
        s: usize,
        name: *const u8,
        len: i32,
        send: *const u8,
        send_len: u32,
        sent: *mut u32,
        ov: *mut u8,
    ) -> i32 {
        let Some(real_addr) = HOOKS.real_connectex.get().copied() else {
            return 0;
        };
        // SAFETY: `HOOKS.real_connectex` was saved from `WSAIoctl(SIO_GET_EXTENSION_FUNCTION_POINTER, WSAID_CONNECTEX)`.
        let real = unsafe { std::mem::transmute::<usize, ConnectEx>(real_addr) };
        PENDING.overlapped_reused(ov as usize);
        let vlan_active = crate::net::vlan::active();
        let own = vlan_active && crate::net::vlan::caller_is_peerparty();
        // SAFETY: Forwarding the caller's socket and address buffer from `ConnectEx`.
        match unsafe {
            plan_connect_with(s, name, len, vlan_active, own, true, || tcp_target(name, len))
        } {
            // SAFETY: Forwarding original `ConnectEx` arguments to the real function.
            ConnectPlan::Pass => unsafe { real(s, name, len, send, send_len, sent, ov) },
            // SAFETY: `buf` is a 28-byte local sockaddr and length is clamped to `ADDR_MAX`.
            ConnectPlan::Rewrite(buf) => unsafe {
                real(s, buf.as_ptr(), len.min(ADDR_MAX), send, send_len, sent, ov)
            },
            ConnectPlan::Refuse(err) => {
                // SAFETY: `WSASetLastError` sets the calling thread's Winsock error code.
                unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
                0
            }
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// WSARecvMsg (an extension function from WSAIoctl): its sender is fixed as
    /// WSARecvFrom's is, now or when it completes.
    unsafe extern "system" fn detour_recvmsg(
        s: usize,
        msg: *mut u8,
        got: *mut u32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let Some(real_addr) = HOOKS.real_recvmsg.get().copied() else {
            return -1;
        };
        // SAFETY: `HOOKS.real_recvmsg` was saved from `WSAIoctl(SIO_GET_EXTENSION_FUNCTION_POINTER, WSAID_WSARECVMSG)`.
        let real = unsafe { std::mem::transmute::<usize, WsaRecvMsg>(real_addr) };
        // SAFETY: Caller passed a valid `WSAMSG` pointer to `WSARecvMsg`.
        let (from, fromlen) = unsafe { msg_name(msg) };
        let track = !ov.is_null()
            && !from.is_null()
            && (STATE.fwd().is_some() || crate::net::vlan::active());
        let mut routine = done;
        if track {
            // SAFETY: `from` is non-null inside a valid `WSAMSG`; `fromlen` points to its `namelen` field.
            let cap = unsafe { *fromlen };
            let orig = (!done.is_null())
                // SAFETY: Non-null `done` is the caller's `LPWSAOVERLAPPED_COMPLETION_ROUTINE`.
                .then(|| unsafe { std::mem::transmute::<*mut u8, Completion>(done) });
            PENDING.note_pending(
                ov as usize,
                Pending {
                    socket: s,
                    from: from as usize,
                    cap,
                    routine: orig,
                    // SAFETY: `ov` is non-null and `ov_event` checks readability before dereferencing.
                    event: unsafe { ov_event(ov) },
                },
            );
            if let Some(f) = orig {
                PENDING.insert_routine(ov as usize, f);
                routine = completion_shim as *const () as *mut u8;
            }
        } else {
            PENDING.overlapped_reused(ov as usize);
        }
        // SAFETY: Forwarding `WSARecvMsg` arguments with our optional completion routine shim.
        let r = unsafe { real(s, msg, got, ov, routine) };
        let err = LastErrorGuard::new();
        if r == 0 {
            if !from.is_null() && (!track || PENDING.take_pending(ov as usize).is_some()) {
                // SAFETY: `from` and `fromlen` belong to the completed `WSARecvMsg` buffer.
                unsafe { fix_from(s, from, fromlen) };
            }
        } else if track && err.saved() != WSA_IO_PENDING as u32 {
            PENDING.take_pending(ov as usize);
            if routine != done {
                PENDING.take_routine(ov as usize);
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    /// WSASendMsg: a datagram to a virtual LAN peer or stand-in goes where sendto's would;
    /// a game broadcast fans out to local virtual LAN slots and relays to remote peers.
    #[inline(never)]
    unsafe extern "system" fn detour_sendmsg(
        s: usize,
        msg: *const u8,
        flags: u32,
        sent: *mut u32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let Some(real_addr) = HOOKS.real_sendmsg.get().copied() else {
            return -1;
        };
        // SAFETY: `HOOKS.real_sendmsg` was saved from `WSAIoctl(SIO_GET_EXTENSION_FUNCTION_POINTER, WSAID_WSASENDMSG)`.
        let real = unsafe { std::mem::transmute::<usize, WsaSendMsg>(real_addr) };
        PENDING.overlapped_reused(ov as usize);
        // SAFETY: Caller passed a valid `WSAMSG` pointer to `WSASendMsg`.
        let (to, len) = unsafe { msg_name(msg) };
        // SAFETY: `len` points to `WSAMSG.namelen` when non-null.
        let len = if len.is_null() { 0 } else { unsafe { *len } };
        // SAFETY: Caller passed a valid `WSAMSG` pointer to `WSASendMsg`.
        let (bufs, count) = unsafe { msg_buffers(msg) };
        let own_udp = resolve_udp_own_in_detour(s, to);
        // SAFETY: Forwarding validated `WSASendMsg` pointers and buffers through `dispatch_udp_send`.
        unsafe {
            dispatch_udp_send(
                UdpSend {
                    socket: s,
                    to,
                    len,
                    own_udp,
                    kind: UdpSendKind::Wsa {
                        sent,
                        ov,
                        done,
                        bufs,
                        count,
                    },
                },
                |max, allow_empty| {
                    if allow_empty {
                        gather_wsabufs_any(bufs, count, max)
                    } else {
                        gather_wsabufs(bufs, count, max)
                    }
                },
                |addr, alen, t_sent, t_ov, t_done| {
                    with_wsamsg_addr(msg, addr, alen, |m| {
                        real(s, m, flags, t_sent, t_ov, t_done)
                    })
                },
                || real(s, msg, flags, sent, ov, done),
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_getacceptexsockaddrs(
        buf: *mut u8,
        recv_len: u32,
        local_len: u32,
        remote_len: u32,
        local_sa: *mut *mut u8,
        local_sa_len: *mut i32,
        remote_sa: *mut *mut u8,
        remote_sa_len: *mut i32,
    ) {
        let Some(real_addr) = HOOKS.real_getacceptexsockaddrs.get().copied() else {
            return;
        };
        // SAFETY: `HOOKS.real_getacceptexsockaddrs` was saved from `WSAIoctl(SIO_GET_EXTENSION_FUNCTION_POINTER, WSAID_GETACCEPTEXSOCKADDRS)`.
        let real = unsafe { std::mem::transmute::<usize, GetAcceptExSockaddrs>(real_addr) };
        // SAFETY: Forwarding original `GetAcceptExSockaddrs` arguments to the real function.
        unsafe {
            real(
                buf,
                recv_len,
                local_len,
                remote_len,
                local_sa,
                local_sa_len,
                remote_sa,
                remote_sa_len,
            )
        };
        let _err = LastErrorGuard::new();
        if crate::net::vlan::active() && !local_sa.is_null() && !local_sa_len.is_null() {
            // SAFETY: Checked `local_sa` is non-null and populated by `real`.
            let sa = unsafe { *local_sa };
            if !sa.is_null() {
                // SAFETY: `sa` and `local_sa_len` point to the local sockaddr output of `GetAcceptExSockaddrs`.
                unsafe { crate::net::vlan::rewrite_local_addr(INVALID_SOCKET, sa, local_sa_len) };
            }
        }
        if !remote_sa.is_null() && !remote_sa_len.is_null() {
            // SAFETY: Checked `remote_sa` is non-null and populated by `real`.
            let sa = unsafe { *remote_sa };
            if !sa.is_null() {
                // SAFETY: `sa` and `remote_sa_len` point to the remote sockaddr output of `GetAcceptExSockaddrs`.
                unsafe { fix_accepted_peer(INVALID_SOCKET, sa, remote_sa_len) };
            }
        }
    }
}
