use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use crate::sys::detour::DetourSlot;

pub(super) type Connect = unsafe extern "system" fn(usize, *const u8, i32) -> i32;
pub(super) type WsaConnect =
    unsafe extern "system" fn(usize, *const u8, i32, *mut u8, *mut u8, *mut u8, *mut u8) -> i32;
pub(super) type SendTo =
    unsafe extern "system" fn(usize, *const u8, i32, i32, *const u8, i32) -> i32;
pub(super) type WsaSendTo = unsafe extern "system" fn(
    usize,
    *const u8,
    u32,
    *mut u32,
    u32,
    *const u8,
    i32,
    *mut u8,
    *mut u8,
) -> i32;
pub(super) type RecvFrom =
    unsafe extern "system" fn(usize, *mut u8, i32, i32, *mut u8, *mut i32) -> i32;
pub(super) type WsaRecvFrom = unsafe extern "system" fn(
    usize,
    *const u8,
    u32,
    *mut u32,
    *mut u32,
    *mut u8,
    *mut i32,
    *mut u8,
    *mut u8,
) -> i32;
pub(super) type Accept = unsafe extern "system" fn(usize, *mut u8, *mut i32) -> usize;
pub(super) type WsaAccept =
    unsafe extern "system" fn(usize, *mut u8, *mut i32, *const u8, usize) -> usize;
pub(super) type GetPeerName = unsafe extern "system" fn(usize, *mut u8, *mut i32) -> i32;
pub(super) type CloseSocket = unsafe extern "system" fn(usize) -> i32;
pub(super) type GetAcceptExSockaddrs = unsafe extern "system" fn(
    *mut u8,
    u32,
    u32,
    u32,
    *mut *mut u8,
    *mut i32,
    *mut *mut u8,
    *mut i32,
);

pub(super) type WsaIoctl = unsafe extern "system" fn(
    usize,
    u32,
    *const u8,
    u32,
    *mut u8,
    u32,
    *mut u32,
    *mut u8,
    *mut u8,
) -> i32;
pub(super) type ConnectEx =
    unsafe extern "system" fn(usize, *const u8, i32, *const u8, u32, *mut u32, *mut u8) -> i32;
pub(super) type GetQueued =
    unsafe extern "system" fn(usize, *mut u32, *mut usize, *mut *mut u8, u32) -> i32;
pub(super) type GetQueuedEx =
    unsafe extern "system" fn(usize, *mut OverlappedEntry, u32, *mut u32, u32, i32) -> i32;
pub(super) type WsaGetResult =
    unsafe extern "system" fn(usize, *mut u8, *mut u32, i32, *mut u32) -> i32;
pub(super) type Completion = unsafe extern "system" fn(u32, u32, *mut u8, u32);
pub(super) type CreateTpIo = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
/// PTP_WIN32_IO_CALLBACK: instance, context, OVERLAPPED, IoResult, bytes, the IO object.
pub(super) type TpIoCallback = unsafe extern "system" fn(usize, usize, *mut u8, u32, usize, usize);
pub(super) type BindIo = unsafe extern "system" fn(usize, usize, u32) -> i32;

pub(super) type WaitOne = unsafe extern "system" fn(usize, u32) -> u32;
pub(super) type WaitOneEx = unsafe extern "system" fn(usize, u32, i32) -> u32;
pub(super) type WaitMany = unsafe extern "system" fn(u32, *const usize, i32, u32) -> u32;
pub(super) type WaitManyEx = unsafe extern "system" fn(u32, *const usize, i32, u32, i32) -> u32;
pub(super) type WsaWaitEvents = unsafe extern "system" fn(u32, *const usize, i32, u32, i32) -> u32;
pub(super) type WsaRecvMsg =
    unsafe extern "system" fn(usize, *mut u8, *mut u32, *mut u8, *mut u8) -> i32;
pub(super) type WsaSendMsg =
    unsafe extern "system" fn(usize, *const u8, u32, *mut u32, *mut u8, *mut u8) -> i32;

pub(super) const INVALID_SOCKET: usize = usize::MAX;
pub(super) const WSA_IO_PENDING: i32 = 997;
pub(super) const WSA_IO_INCOMPLETE: i32 = 996;

/// OVERLAPPED_ENTRY.
#[repr(C)]
pub(super) struct OverlappedEntry {
    pub(super) _key: usize,
    pub(super) ov: *mut u8,
    pub(super) internal: usize,
    pub(super) _bytes: u32,
}

/// A thread-pool IO object's callback and context, behind ours.
pub(super) struct TpWrap {
    pub(super) callback: TpIoCallback,
    pub(super) context: usize,
}

/// All armed detours, saved trampolines, and Winsock extension function pointers for `ipfwd`.
///
/// Every slot is write-once (`DetourSlot` / `OnceLock`) at hook installation or first `WSAIoctl` /
/// `BindIoCompletionCallback` discovery, so hot-path reads are lock-free.
pub(super) struct IpfwdHooks {
    pub(super) connect: DetourSlot<Connect>,
    pub(super) wsaconnect: DetourSlot<WsaConnect>,
    pub(super) sendto: DetourSlot<SendTo>,
    pub(super) wsasendto: DetourSlot<WsaSendTo>,
    pub(super) recvfrom: DetourSlot<RecvFrom>,
    pub(super) wsarecvfrom: DetourSlot<WsaRecvFrom>,
    pub(super) accept: DetourSlot<Accept>,
    pub(super) wsaaccept: DetourSlot<WsaAccept>,
    pub(super) getpeername: DetourSlot<GetPeerName>,
    pub(super) closesocket: DetourSlot<CloseSocket>,
    pub(super) wsaioctl: DetourSlot<WsaIoctl>,
    pub(super) getqueued: DetourSlot<GetQueued>,
    pub(super) getqueued_ex: DetourSlot<GetQueuedEx>,
    pub(super) wsagetresult: DetourSlot<WsaGetResult>,
    pub(super) create_tp_io: DetourSlot<CreateTpIo>,
    /// kernel32 has its own copy of CreateThreadpoolIo (Windows 11 24H2: it doesn't call
    /// kernelbase's), so both are detoured.
    pub(super) create_tp_io_k32: DetourSlot<CreateTpIo>,
    pub(super) bind_io: DetourSlot<BindIo>,
    pub(super) wait_one: DetourSlot<WaitOne>,
    pub(super) wait_one_ex: DetourSlot<WaitOneEx>,
    pub(super) wait_many: DetourSlot<WaitMany>,
    pub(super) wait_many_ex: DetourSlot<WaitManyEx>,
    pub(super) wsa_wait: DetourSlot<WsaWaitEvents>,

    pub(super) connect_prologue: OnceLock<[u8; 14]>,
    /// The provider's ConnectEx that WSAIoctl handed out first; ours goes out in its place.
    pub(super) real_connectex: OnceLock<usize>,
    pub(super) real_recvmsg: OnceLock<usize>,
    pub(super) real_sendmsg: OnceLock<usize>,
    pub(super) real_getacceptexsockaddrs: OnceLock<usize>,
    /// The routine BindIoCompletionCallback was first given for a socket: ours goes in its
    /// place (it gets no context to say whose it is, so only one is stood in for; a
    /// runtime's IO thread pool uses one for every handle).
    pub(super) bind_routine: OnceLock<usize>,
    pub(super) bind_second_routine_said: AtomicBool,
}

impl IpfwdHooks {
    pub(super) const fn new() -> Self {
        Self {
            connect: DetourSlot::new(),
            wsaconnect: DetourSlot::new(),
            sendto: DetourSlot::new(),
            wsasendto: DetourSlot::new(),
            recvfrom: DetourSlot::new(),
            wsarecvfrom: DetourSlot::new(),
            accept: DetourSlot::new(),
            wsaaccept: DetourSlot::new(),
            getpeername: DetourSlot::new(),
            closesocket: DetourSlot::new(),
            wsaioctl: DetourSlot::new(),
            getqueued: DetourSlot::new(),
            getqueued_ex: DetourSlot::new(),
            wsagetresult: DetourSlot::new(),
            create_tp_io: DetourSlot::new(),
            create_tp_io_k32: DetourSlot::new(),
            bind_io: DetourSlot::new(),
            wait_one: DetourSlot::new(),
            wait_one_ex: DetourSlot::new(),
            wait_many: DetourSlot::new(),
            wait_many_ex: DetourSlot::new(),
            wsa_wait: DetourSlot::new(),
            connect_prologue: OnceLock::new(),
            real_connectex: OnceLock::new(),
            real_recvmsg: OnceLock::new(),
            real_sendmsg: OnceLock::new(),
            real_getacceptexsockaddrs: OnceLock::new(),
            bind_routine: OnceLock::new(),
            bind_second_routine_said: AtomicBool::new(false),
        }
    }
}

pub(super) static HOOKS: IpfwdHooks = IpfwdHooks::new();
