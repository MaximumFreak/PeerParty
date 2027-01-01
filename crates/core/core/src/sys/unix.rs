//! `sys` on Linux and other Unix-likes: POSIX calls and the `/proc` files (`procfs`).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::procfs;

/// `$XDG_DATA_HOME/peerparty`, else `~/.local/share/peerparty`. Only absolute
/// locations count (the XDG Base Directory rules).
pub fn os_data_dir() -> Option<PathBuf> {
    let absolute = |v: std::ffi::OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    std::env::var_os("XDG_DATA_HOME")
        .and_then(absolute)
        .or_else(|| {
            std::env::var_os("HOME")
                .and_then(absolute)
                .map(|h| h.join(".local").join("share"))
        })
        .map(|d| d.join("peerparty"))
}

/// The account's name.
pub fn user_name() -> Option<String> {
    std::env::var("USER")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("LOGNAME").ok().filter(|v| !v.is_empty()))
}

/// An exclusive `flock` on `fd`, without waiting.
fn flock_now(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is an open file descriptor owned by the caller.
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Opens (creating) `path` with an exclusive lock on it: fails while another open of it
/// (in this process or another) has the lock, and holds it until the `File` is dropped.
pub fn lock_exclusive(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    flock_now(f.as_raw_fd())?;
    Ok(f)
}

/// Creates a peer board file for this copy to write, locked while we run: it's made
/// locked beside `path` and renamed over it, so nobody finds it unlocked and takes its
/// copy for gone.
pub fn open_board(path: &Path) -> io::Result<File> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static BOARD_NONCE: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let pid = std::process::id();
    for _ in 0..16 {
        let n = BOARD_NONCE.fetch_add(1, Ordering::Relaxed);
        let fresh = path.with_file_name(format!("{name}.{pid}.{n}.new"));
        let f = match OpenOptions::new().create_new(true).write(true).open(&fresh) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let res = flock_now(f.as_raw_fd()).and_then(|()| {
            fs::rename(&fresh, path)?;
            Ok(f)
        });
        if res.is_err() {
            let _ = fs::remove_file(&fresh);
        }
        return res;
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique board temp file",
    ))
}

/// Deletes a peer board file whose copy has gone (nobody holds its lock); false while
/// its copy still has it. A file already gone counts as deleted.
pub fn remove_if_unheld(path: &Path) -> bool {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    if flock_now(f.as_raw_fd()).is_err() {
        return false;
    }
    // Still the file at `path`, not one its copy has since put there.
    let same = match (f.metadata(), fs::metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    };
    same && fs::remove_file(path).is_ok()
}

/// The program a running process was started from; None when it has ended, or when we
/// may not see its program (another account's, as on Windows).
pub fn process_exe(pid: u32) -> Option<String> {
    // Not 0, and not a negative pid_t: those name process groups.
    let id = libc::pid_t::try_from(pid).ok().filter(|&p| p > 0)?;
    // Signal 0 only asks whether the process exists; EPERM: it does, as another user's.
    // SAFETY: `id` is validated positive (`> 0`); signal 0 only probes process existence.
    if unsafe { libc::kill(id, 0) } != 0
        && io::Error::last_os_error().raw_os_error() != Some(libc::EPERM)
    {
        return None;
    }
    // A zombie still answers kill until its parent reaps it.
    if fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|s| procfs::ended(&s)) {
        return None;
    }
    let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(exe.to_string_lossy().into_owned())
}

/// Whether the process has a visible window. There's no one way to ask outside a
/// display server's own API, so every process is taken to have one: a slot's holder
/// that still runs is a copy that's playing, and the next slot is taken at once rather
/// than waited for (a quitting copy lets its slot go itself: `Lan::release_slot`).
pub fn has_visible_window(_pid: u32) -> bool {
    true
}

/// The (address, mask) of each IPv4 address on an interface that's up, as the bytes are
/// on the wire (`getifaddrs`).
pub fn ipv4_networks() -> Vec<([u8; 4], [u8; 4])> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid out-pointer; any populated list is freed via `freeifaddrs` below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut p = head;
    while !p.is_null() {
        // A node of the list getifaddrs made, freed below.
        // SAFETY: `p` is a non-null node from `getifaddrs`, freed after the loop.
        let ifa = unsafe { &*p };
        p = ifa.ifa_next;
        if ifa.ifa_flags & libc::IFF_UP as libc::c_uint == 0
            || ifa.ifa_addr.is_null()
            || ifa.ifa_netmask.is_null()
        {
            continue;
        }
        // SAFETY: `ifa.ifa_addr` and `ifa.ifa_netmask` are verified non-null and point to valid `sockaddr` values.
        let (addr_family, mask_family) = unsafe {
            (
                libc::c_int::from((*ifa.ifa_addr).sa_family),
                libc::c_int::from((*ifa.ifa_netmask).sa_family),
            )
        };
        if addr_family != libc::AF_INET || mask_family != libc::AF_INET {
            continue;
        }
        // An AF_INET address is a sockaddr_in; the mask beside it is one too.
        // SAFETY: An `AF_INET` address and its netmask are valid `sockaddr_in` values.
        let (a, m) = unsafe {
            (
                ifa.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned(),
                ifa.ifa_netmask.cast::<libc::sockaddr_in>().read_unaligned(),
            )
        };
        out.push((
            a.sin_addr.s_addr.to_ne_bytes(),
            m.sin_addr.s_addr.to_ne_bytes(),
        ));
    }
    // SAFETY: `head` was returned by a successful `getifaddrs` call and is freed once here.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// The default route's gateway (`/proc/net/route`). Sends nothing.
pub fn default_gateway() -> Option<Ipv4Addr> {
    procfs::default_gateway(&fs::read_to_string("/proc/net/route").ok()?)
}

/// The local addresses of `pid`'s TCP listeners (`tcp`) or UDP sockets: the sockets in
/// `/proc/net/{tcp,tcp6,udp,udp6}` whose inodes are among `/proc/<pid>/fd`'s. IPv4 ones
/// first. None when those can't be read (no `/proc`).
pub fn sockets_of(pid: u32, tcp: bool) -> Option<Vec<SocketAddr>> {
    let mut ours = HashSet::new();
    for e in fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        if let Some(inode) = fs::read_link(e.path())
            .ok()
            .and_then(|l| procfs::socket_inode(&l.to_string_lossy()))
        {
            ours.insert(inode);
        }
    }
    let (v4, v6) = if tcp {
        ("/proc/net/tcp", "/proc/net/tcp6")
    } else {
        ("/proc/net/udp", "/proc/net/udp6")
    };
    let v4 = fs::read_to_string(v4).ok()?;
    // No IPv6 table without IPv6.
    let v6 = fs::read_to_string(v6).unwrap_or_default();
    let rows = procfs::sockets(&v4, tcp)
        .into_iter()
        .chain(procfs::sockets(&v6, tcp));
    Some(
        rows.filter(|(_, inode)| ours.contains(inode))
            .map(|(addr, _)| addr)
            .collect(),
    )
}

/// Asks for receive and send buffers of `bytes` on `sock` (best effort: the system may
/// give less, or cap it).
pub fn udp_buffers(sock: &UdpSocket, bytes: i32) {
    for opt in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        let _ = set_int(sock.as_raw_fd(), libc::SOL_SOCKET, opt, bytes);
    }
}

fn sockaddr_from_storage(
    storage: &libc::sockaddr_storage,
    len: libc::socklen_t,
) -> Option<SocketAddr> {
    match libc::c_int::from(storage.ss_family) {
        libc::AF_INET => {
            if (len as usize) < size_of::<libc::sockaddr_in>() {
                return None;
            }
            // SAFETY: `ss_family == AF_INET` and `len >= size_of::<sockaddr_in>()`.
            let sin = unsafe {
                (storage as *const libc::sockaddr_storage)
                    .cast::<libc::sockaddr_in>()
                    .read_unaligned()
            };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            let port = u16::from_be(sin.sin_port);
            Some(SocketAddr::from((ip, port)))
        }
        libc::AF_INET6 => {
            if (len as usize) < size_of::<libc::sockaddr_in6>() {
                return None;
            }
            // SAFETY: `ss_family == AF_INET6` and `len >= size_of::<sockaddr_in6>()`.
            let sin6 = unsafe {
                (storage as *const libc::sockaddr_storage)
                    .cast::<libc::sockaddr_in6>()
                    .read_unaligned()
            };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            let port = u16::from_be(sin6.sin6_port);
            Some(SocketAddr::V6(SocketAddrV6::new(
                ip,
                port,
                u32::from_be(sin6.sin6_flowinfo),
                sin6.sin6_scope_id,
            )))
        }
        _ => None,
    }
}

/// Drains up to `bufs.len()` immediately-available datagrams from `sock` without blocking
/// or mutating socket flags, appending `(base_idx + i, len, from)` to `out`.
#[cfg(target_os = "linux")]
pub fn recv_batch_nonblocking(
    sock: &UdpSocket,
    bufs: &mut [Vec<u8>],
    base_idx: usize,
    out: &mut Vec<(usize, usize, SocketAddr)>,
) {
    recv_batch_nonblocking_with_headroom(sock, bufs, base_idx, 0, out);
}

/// Drains up to `bufs.len()` immediately-available datagrams from `sock` starting at
/// byte offset `head_pad` inside each buffer so callers can prepend headers in place.
#[cfg(target_os = "linux")]
pub fn recv_batch_nonblocking_with_headroom(
    sock: &UdpSocket,
    bufs: &mut [Vec<u8>],
    base_idx: usize,
    head_pad: usize,
    out: &mut Vec<(usize, usize, SocketAddr)>,
) {
    const MAX_BATCH: usize = 32;
    let cap = bufs.len().min(MAX_BATCH);
    if cap == 0 || bufs.iter().take(cap).any(|b| b.len() < head_pad) {
        return;
    }
    // SAFETY: `sockaddr_storage` is a plain C struct where zero is valid.
    let mut addrs: [libc::sockaddr_storage; MAX_BATCH] = unsafe { std::mem::zeroed() };
    // SAFETY: `iovec` is a plain C struct; entries are populated before `recvmmsg`.
    let mut iovs: [libc::iovec; MAX_BATCH] = unsafe { std::mem::zeroed() };
    // SAFETY: `mmsghdr` is a plain C struct; entries are populated before `recvmmsg`.
    let mut msgs: [libc::mmsghdr; MAX_BATCH] = unsafe { std::mem::zeroed() };
    for ((buf, addr), (iov, msg)) in bufs
        .iter_mut()
        .zip(addrs.iter_mut())
        .zip(iovs.iter_mut().zip(msgs.iter_mut()))
        .take(cap)
    {
        let Some(slice) = buf.get_mut(head_pad..) else {
            return;
        };
        iov.iov_base = slice.as_mut_ptr().cast();
        iov.iov_len = slice.len();
        msg.msg_hdr.msg_name = (addr as *mut libc::sockaddr_storage).cast();
        msg.msg_hdr.msg_namelen = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        msg.msg_hdr.msg_iov = iov;
        msg.msg_hdr.msg_iovlen = 1 as _;
    }
    // SAFETY: `msgs`, `iovs`, `addrs`, and `bufs` live across `recvmmsg` with valid lengths.
    let n = unsafe {
        libc::recvmmsg(
            sock.as_raw_fd(),
            msgs.as_mut_ptr(),
            cap as libc::c_uint,
            libc::MSG_DONTWAIT as _,
            std::ptr::null_mut(),
        )
    };
    if n <= 0 {
        return;
    }
    for (i, ((msg, addr), buf)) in msgs
        .iter()
        .zip(addrs.iter())
        .zip(bufs.iter())
        .take((n as usize).min(cap))
        .enumerate()
    {
        let avail = buf.len().saturating_sub(head_pad);
        let len = (msg.msg_len as usize).min(avail);
        if let Some(addr) = sockaddr_from_storage(addr, msg.msg_hdr.msg_namelen) {
            out.push((base_idx + i, len, addr));
        }
    }
}

/// Drains up to `bufs.len()` immediately-available datagrams from `sock` without blocking
/// or mutating socket flags, appending `(base_idx + i, len, from)` to `out`.
#[cfg(not(target_os = "linux"))]
pub fn recv_batch_nonblocking(
    sock: &UdpSocket,
    bufs: &mut [Vec<u8>],
    base_idx: usize,
    out: &mut Vec<(usize, usize, SocketAddr)>,
) {
    recv_batch_nonblocking_with_headroom(sock, bufs, base_idx, 0, out);
}

/// Drains up to `bufs.len()` immediately-available datagrams from `sock` starting at
/// byte offset `head_pad` inside each buffer so callers can prepend headers in place.
#[cfg(not(target_os = "linux"))]
pub fn recv_batch_nonblocking_with_headroom(
    sock: &UdpSocket,
    bufs: &mut [Vec<u8>],
    base_idx: usize,
    head_pad: usize,
    out: &mut Vec<(usize, usize, SocketAddr)>,
) {
    let fd = sock.as_raw_fd();
    for (i, buf) in bufs.iter_mut().enumerate() {
        let Some(slice) = buf.get_mut(head_pad..) else {
            break;
        };
        // SAFETY: `sockaddr_storage` is a plain C struct where all-zero bytes are valid.
        let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let mut addrlen = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        // SAFETY: `slice` and `storage` are valid writable buffers for `recvfrom`.
        let n = unsafe {
            libc::recvfrom(
                fd,
                slice.as_mut_ptr().cast(),
                slice.len(),
                libc::MSG_DONTWAIT,
                (&mut storage as *mut libc::sockaddr_storage).cast(),
                &mut addrlen,
            )
        };
        if n < 0 {
            break;
        }
        let len = (n as usize).min(slice.len());
        if let Some(addr) = sockaddr_from_storage(&storage, addrlen) {
            out.push((base_idx + i, len, addr));
        }
    }
}

#[cfg(target_os = "linux")]
fn sockaddr_into_storage(addr: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: `sockaddr_storage` is a plain C struct where all-zero bytes are valid.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    match addr {
        SocketAddr::V4(v4) => {
            // SAFETY: `sockaddr_in` is a plain C struct where all-zero bytes are valid.
            let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_port = v4.port().to_be();
            sin.sin_addr.s_addr = u32::from(*v4.ip()).to_be();
            // SAFETY: `sockaddr_storage` is at least as large as `sockaddr_in`.
            unsafe {
                (&mut storage as *mut libc::sockaddr_storage)
                    .cast::<libc::sockaddr_in>()
                    .write_unaligned(sin);
            }
            (storage, size_of::<libc::sockaddr_in>() as libc::socklen_t)
        }
        SocketAddr::V6(v6) => {
            // SAFETY: `sockaddr_in6` is a plain C struct where all-zero bytes are valid.
            let mut sin6: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_port = v6.port().to_be();
            sin6.sin6_flowinfo = v6.flowinfo().to_be();
            sin6.sin6_addr.s6_addr = v6.ip().octets();
            sin6.sin6_scope_id = v6.scope_id();
            // SAFETY: `sockaddr_storage` is at least as large as `sockaddr_in6`.
            unsafe {
                (&mut storage as *mut libc::sockaddr_storage)
                    .cast::<libc::sockaddr_in6>()
                    .write_unaligned(sin6);
            }
            (storage, size_of::<libc::sockaddr_in6>() as libc::socklen_t)
        }
    }
}

/// Sends `pkts` (`(payload, destination)`) over `sock`, batching up to 64 datagrams per
/// `sendmmsg` syscall on Linux. Returns the number of datagrams accepted by the OS.
#[cfg(target_os = "linux")]
pub fn send_batch(sock: &UdpSocket, pkts: &[(&[u8], SocketAddr)]) -> usize {
    if pkts.is_empty() {
        return 0;
    }
    if let [pkt] = pkts {
        return usize::from(sock.send_to(pkt.0, pkt.1).is_ok());
    }
    const MAX_BATCH: usize = 64;
    let fd = sock.as_raw_fd();
    // SAFETY: `sockaddr_storage` is a plain C struct where zero is valid.
    let mut addrs: [libc::sockaddr_storage; MAX_BATCH] = unsafe { std::mem::zeroed() };
    // SAFETY: `iovec` is a plain C struct; entries are populated before `sendmmsg`.
    let mut iovs: [libc::iovec; MAX_BATCH] = unsafe { std::mem::zeroed() };
    // SAFETY: `mmsghdr` is a plain C struct; entries are populated before `sendmmsg`.
    let mut msgs: [libc::mmsghdr; MAX_BATCH] = unsafe { std::mem::zeroed() };
    let mut total_sent = 0usize;

    for chunk in pkts.chunks(MAX_BATCH) {
        let len = chunk.len();
        for (((&(data, dst), addr), iov), msg) in chunk
            .iter()
            .zip(addrs.iter_mut())
            .zip(iovs.iter_mut())
            .zip(msgs.iter_mut())
        {
            let (storage, addr_len) = sockaddr_into_storage(dst);
            *addr = storage;
            iov.iov_base = data.as_ptr() as *mut libc::c_void;
            iov.iov_len = data.len();
            // SAFETY: `libc::msghdr` is a plain C struct where zero is valid.
            msg.msg_hdr = unsafe { std::mem::zeroed() };
            msg.msg_hdr.msg_namelen = addr_len;
            msg.msg_hdr.msg_iovlen = 1 as _;
            msg.msg_len = 0;
        }
        let addrs_ptr = addrs.as_mut_ptr();
        let iovs_ptr = iovs.as_mut_ptr();
        for (i, msg) in msgs.iter_mut().take(len).enumerate() {
            // SAFETY: `i < len <= MAX_BATCH`, so `addrs_ptr.add(i)` is in bounds.
            msg.msg_hdr.msg_name = unsafe { addrs_ptr.add(i).cast() };
            // SAFETY: `i < len <= MAX_BATCH`, so `iovs_ptr.add(i)` is in bounds.
            msg.msg_hdr.msg_iov = unsafe { iovs_ptr.add(i) };
        }
        let mut offset = 0usize;
        while offset < len {
            // SAFETY: `offset < len <= MAX_BATCH` and all referenced buffers outlive `sendmmsg`.
            let n = unsafe {
                libc::sendmmsg(
                    fd,
                    msgs.as_mut_ptr().add(offset),
                    (len - offset) as libc::c_uint,
                    0,
                )
            };
            if n > 0 {
                let sent = (n as usize).min(len - offset);
                offset += sent;
                total_sent += sent;
            } else if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock
                    || matches!(
                        err.raw_os_error(),
                        Some(libc::EBADF | libc::ENOTSOCK | libc::ENOBUFS | libc::ENOMEM)
                    )
                {
                    return total_sent;
                }
                // Destination-specific failure (e.g. ENETUNREACH/EMSGSIZE): skip this
                // packet and continue so other peers in the batch are unaffected.
                offset += 1;
            } else {
                return total_sent;
            }
        }
    }
    total_sent
}

/// Sends `pkts` (`(payload, destination)`) over `sock`. Returns the number of datagrams
/// accepted by the OS.
#[cfg(not(target_os = "linux"))]
pub fn send_batch(sock: &UdpSocket, pkts: &[(&[u8], SocketAddr)]) -> usize {
    super::send_batch_seq(sock, pkts)
}

fn set_int(fd: RawFd, level: libc::c_int, opt: libc::c_int, v: libc::c_int) -> io::Result<()> {
    // SAFETY: `&v` is a valid initialized `libc::c_int` matching `size_of::<libc::c_int>()`.
    let r = unsafe {
        libc::setsockopt(
            fd,
            level,
            opt,
            (&v as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if r != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Turns on TCP keepalive with our timings (to the second; Linux's default waits two
/// hours before the first probe).
pub fn keepalive(stream: &TcpStream, idle: Duration, every: Duration) -> io::Result<()> {
    let fd = stream.as_raw_fd();
    set_int(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1)?;
    let secs = |d: Duration| d.as_secs().clamp(1, i32::MAX as u64) as libc::c_int;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        set_int(fd, libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, secs(idle))?;
        set_int(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, secs(every))?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = (secs(idle), secs(every));
    Ok(())
}

/// A UDP socket on `ip:port` that every copy on this machine can share (SO_REUSEADDR:
/// each gets the broadcasts), with broadcast on. std can't set SO_REUSEADDR before
/// bind, so this builds the socket itself.
pub fn shared_udp_socket(ip: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
    // SAFETY: Standard POSIX socket creation with constant arguments.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_UDP) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // Ours alone from here: closed on every way out.
    // SAFETY: `fd` is a freshly created socket owned solely by this function.
    let sock = unsafe { OwnedFd::from_raw_fd(fd) };
    // Not passed on to programs this one starts, as std's own sockets aren't.
    // SAFETY: `fd` is open and owned by `sock`; `FD_CLOEXEC` prevents inheritance by children.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for opt in [libc::SO_REUSEADDR, libc::SO_BROADCAST] {
        set_int(fd, libc::SOL_SOCKET, opt, 1)?;
    }
    // SAFETY: `sockaddr_in` is a plain C struct where all-zero bytes are valid.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = port.to_be();
    addr.sin_addr.s_addr = u32::from(ip).to_be();
    // SAFETY: `addr` is a valid initialized `sockaddr_in` matching `size_of::<sockaddr_in>()`.
    let r = unsafe {
        libc::bind(
            fd,
            (&addr as *const libc::sockaddr_in).cast(),
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(UdpSocket::from(sock))
}

/// Waits up to `timeout` for `listener` to become readable (incoming connection or
/// socket error ready for `accept`), retrying on `EINTR`. Returns `Ok(true)` if ready,
/// `Ok(false)` on timeout.
pub fn wait_listener_readable(listener: &TcpListener, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now().checked_add(timeout);
    let mut pfd = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let ms = match deadline {
            Some(dl) => {
                let remaining = dl.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    0
                } else {
                    remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int
                }
            }
            None => -1,
        };
        pfd.revents = 0;
        // SAFETY: `pfd` is a valid stack-allocated `libc::pollfd` with count 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc > 0 {
            return Ok(true);
        }
        if rc == 0 {
            return Ok(false);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            if deadline.is_some_and(|dl| Instant::now() >= dl) {
                return Ok(false);
            }
            continue;
        }
        return Err(err);
    }
}

/// Waits until either `a` or `b` is ready for one of the requested `PollInterest`
/// operations, or `timeout` elapses (`None` waits indefinitely), retrying on `EINTR`.
pub fn poll_tcp_pair(
    a: &TcpStream,
    want_a: super::PollInterest,
    b: &TcpStream,
    want_b: super::PollInterest,
    timeout: Option<Duration>,
) -> io::Result<(super::PollReady, super::PollReady)> {
    let events_of = |w: super::PollInterest| -> libc::c_short {
        let mut e = 0;
        if w.read {
            e |= libc::POLLIN;
        }
        if w.write {
            e |= libc::POLLOUT;
        }
        e
    };
    let ev_a = events_of(want_a);
    let ev_b = events_of(want_b);
    if ev_a == 0 && ev_b == 0 {
        return Ok((super::PollReady::default(), super::PollReady::default()));
    }
    let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
    let mut pfds = [
        libc::pollfd {
            fd: if ev_a != 0 { a.as_raw_fd() } else { -1 },
            events: ev_a,
            revents: 0,
        },
        libc::pollfd {
            fd: if ev_b != 0 { b.as_raw_fd() } else { -1 },
            events: ev_b,
            revents: 0,
        },
    ];
    let decode = |revents: libc::c_short, want: super::PollInterest| -> super::PollReady {
        let err = (revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0;
        super::PollReady {
            read: (revents & libc::POLLIN) != 0 || (want.read && err),
            write: (revents & libc::POLLOUT) != 0 || (want.write && err),
        }
    };
    loop {
        let ms = match (timeout, deadline) {
            (None, _) => -1,
            (Some(_), Some(dl)) => {
                let remaining = dl.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    0
                } else {
                    remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int
                }
            }
            (Some(_), None) => libc::c_int::MAX,
        };
        let [pfd0, pfd1] = &mut pfds;
        pfd0.revents = 0;
        pfd1.revents = 0;
        // SAFETY: `pfds` is a valid stack-allocated array of 2 `libc::pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, ms) };
        if rc > 0 {
            let [pfd0, pfd1] = pfds;
            return Ok((decode(pfd0.revents, want_a), decode(pfd1.revents, want_b)));
        }
        if rc == 0 {
            return Ok((super::PollReady::default(), super::PollReady::default()));
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            if deadline.is_some_and(|dl| Instant::now() >= dl) {
                return Ok((super::PollReady::default(), super::PollReady::default()));
            }
            continue;
        }
        return Err(err);
    }
}
