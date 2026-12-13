use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use retour::GenericDetour;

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
/// Every slot is write-once (`OnceLock`) at hook installation or first `WSAIoctl` /
/// `BindIoCompletionCallback` discovery, so hot-path reads are lock-free.
pub(super) struct IpfwdHooks {
    pub(super) connect: OnceLock<GenericDetour<Connect>>,
    pub(super) wsaconnect: OnceLock<GenericDetour<WsaConnect>>,
    pub(super) sendto: OnceLock<GenericDetour<SendTo>>,
    pub(super) wsasendto: OnceLock<GenericDetour<WsaSendTo>>,
    pub(super) recvfrom: OnceLock<GenericDetour<RecvFrom>>,
    pub(super) wsarecvfrom: OnceLock<GenericDetour<WsaRecvFrom>>,
    pub(super) accept: OnceLock<GenericDetour<Accept>>,
    pub(super) wsaaccept: OnceLock<GenericDetour<WsaAccept>>,
    pub(super) getpeername: OnceLock<GenericDetour<GetPeerName>>,
    pub(super) closesocket: OnceLock<GenericDetour<CloseSocket>>,
    pub(super) wsaioctl: OnceLock<GenericDetour<WsaIoctl>>,
    pub(super) getqueued: OnceLock<GenericDetour<GetQueued>>,
    pub(super) getqueued_ex: OnceLock<GenericDetour<GetQueuedEx>>,
    pub(super) wsagetresult: OnceLock<GenericDetour<WsaGetResult>>,
    pub(super) create_tp_io: OnceLock<GenericDetour<CreateTpIo>>,
    /// kernel32 has its own copy of CreateThreadpoolIo (Windows 11 24H2: it doesn't call
    /// kernelbase's), so both are detoured.
    pub(super) create_tp_io_k32: OnceLock<GenericDetour<CreateTpIo>>,
    pub(super) bind_io: OnceLock<GenericDetour<BindIo>>,
    pub(super) wait_one: OnceLock<GenericDetour<WaitOne>>,
    pub(super) wait_one_ex: OnceLock<GenericDetour<WaitOneEx>>,
    pub(super) wait_many: OnceLock<GenericDetour<WaitMany>>,
    pub(super) wait_many_ex: OnceLock<GenericDetour<WaitManyEx>>,
    pub(super) wsa_wait: OnceLock<GenericDetour<WsaWaitEvents>>,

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
            connect: OnceLock::new(),
            wsaconnect: OnceLock::new(),
            sendto: OnceLock::new(),
            wsasendto: OnceLock::new(),
            recvfrom: OnceLock::new(),
            wsarecvfrom: OnceLock::new(),
            accept: OnceLock::new(),
            wsaaccept: OnceLock::new(),
            getpeername: OnceLock::new(),
            closesocket: OnceLock::new(),
            wsaioctl: OnceLock::new(),
            getqueued: OnceLock::new(),
            getqueued_ex: OnceLock::new(),
            wsagetresult: OnceLock::new(),
            create_tp_io: OnceLock::new(),
            create_tp_io_k32: OnceLock::new(),
            bind_io: OnceLock::new(),
            wait_one: OnceLock::new(),
            wait_one_ex: OnceLock::new(),
            wait_many: OnceLock::new(),
            wait_many_ex: OnceLock::new(),
            wsa_wait: OnceLock::new(),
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
