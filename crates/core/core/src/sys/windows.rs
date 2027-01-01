//! `sys` on Windows: Win32, the IP Helper API and winsock.

use std::fs::{File, OpenOptions};
use std::io;
use std::mem::offset_of;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawSocket, FromRawSocket, RawSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_sys::Win32::NetworkManagement::IpHelper::{
    MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID, MIB_UDPTABLE_OWNER_PID,
};

/// `%LOCALAPPDATA%\peerparty`.
pub fn os_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|d| d.join("peerparty"))
}

/// The Windows account's name.
pub fn user_name() -> Option<String> {
    std::env::var("USERNAME").ok().filter(|v| !v.is_empty())
}

/// Opens (creating) `path` shared with nobody: fails while another handle has it open,
/// and holds it so until the `File` is dropped.
pub fn lock_exclusive(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
}

/// Creates (or empties) a peer board file for this copy to write. FILE_SHARE_READ only:
/// others may read it, nobody may delete it while we run.
pub fn open_board(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .share_mode(1)
        .open(path)
}

/// Deletes a peer board file whose copy has gone; false while its copy still has it.
pub fn remove_if_unheld(path: &Path) -> bool {
    std::fs::remove_file(path).is_ok()
}

/// The program a running process was started from; None when it has ended.
pub fn process_exe(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        QueryFullProcessImageNameW, WaitForSingleObject,
    };
    // SAFETY: Standard Win32 process handle lifecycle (`OpenProcess` -> query -> `CloseHandle`).
    unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if h.is_null() {
            return None;
        }
        let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(h);
        (alive && ok).then(|| String::from_utf16_lossy(buf.get(..len as usize).unwrap_or(&buf)))
    }
}

/// Whether the process has a visible top-level window.
pub fn has_visible_window(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows_sys::core::BOOL;
    struct Find {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `EnumWindows` passes `&mut f` from `has_visible_window` synchronously on this thread.
        let f = unsafe { &mut *(l as *mut Find) };
        let mut pid = 0;
        // SAFETY: `hwnd` is supplied by `EnumWindows` and `pid` is a valid writable local.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        // SAFETY: `hwnd` is a valid window handle passed by `EnumWindows`.
        if pid == f.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
            f.found = true;
            return 0;
        }
        1
    }
    let mut f = Find { pid, found: false };
    // SAFETY: `f` outlives the synchronous `EnumWindows` call.
    unsafe { EnumWindows(Some(each), &mut f as *mut Find as LPARAM) };
    f.found
}

/// The rows of a table the IP Helper API filled into `buf` (a row count, then the rows
/// from byte `rows_at`), from its first `len` bytes: never more rows than the count
/// says, nor than those bytes hold.
///
/// # Safety
/// `R` is the table's row type, and plain data: any bytes make a valid `R`.
unsafe fn table_rows<R: Copy>(buf: &[u64], len: usize, rows_at: usize) -> &[R] {
    let len = len.min(buf.len() * 8);
    debug_assert!(align_of::<R>() <= align_of::<u64>() && rows_at.is_multiple_of(align_of::<R>()));
    if len < 4 || rows_at > len {
        return &[];
    }
    let base = buf.as_ptr().cast::<u8>();
    // SAFETY: `buf` is non-empty, `len >= 4`, and `u64` alignment covers `u32`.
    let count = unsafe { base.cast::<u32>().read() } as usize;
    let fits = (len - rows_at) / size_of::<R>();
    // SAFETY: At most `fits` rows from `rows_at`, all within `len <= buf.len() * 8` bytes.
    unsafe { std::slice::from_raw_parts(base.add(rows_at).cast::<R>(), count.min(fits)) }
}

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const MAX_TABLE_BYTES: u32 = 64 << 20;

/// One of the system's tables, as `fill` (given the buffer and its size in bytes, which
/// it sets to the size needed when the buffer is too small) reads it: the buffer and how
/// many of its bytes hold the table. `None` when it can't be read.
fn read_table(fill: impl Fn(*mut core::ffi::c_void, &mut u32) -> u32) -> Option<(Vec<u64>, usize)> {
    let mut size = 0u32;
    for _ in 0..4 {
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let mut len = (buf.len() * 8) as u32;
        let rc = fill(buf.as_mut_ptr().cast(), &mut len);
        if rc == 0 {
            let len = (len as usize).min(buf.len() * 8);
            return Some((buf, len));
        }
        if rc != ERROR_INSUFFICIENT_BUFFER || len > MAX_TABLE_BYTES {
            break;
        }
        size = len;
    }
    None
}

/// The (address, mask) of each IPv4 address this PC has, as the bytes are on the wire.
pub fn ipv4_networks() -> Vec<([u8; 4], [u8; 4])> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetIpAddrTable, MIB_IPADDRROW_XP, MIB_IPADDRTABLE,
    };
    let (buf, len) =
        // SAFETY: `buf` and `len` come from `read_table` with matching writable capacity.
        read_table(|buf, len| unsafe { GetIpAddrTable(buf.cast(), len, 0) }).unwrap_or_default();
    // SAFETY: the table's own row type, all integers.
    let rows: &[MIB_IPADDRROW_XP] =
        unsafe { table_rows(&buf, len, offset_of!(MIB_IPADDRTABLE, table)) };
    rows.iter()
        .map(|r| (r.dwAddr.to_ne_bytes(), r.dwMask.to_ne_bytes()))
        .collect()
}

/// The next hop toward the internet (the route to 8.8.8.8). Sends nothing.
pub fn default_gateway() -> Option<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};
    // SAFETY: `MIB_IPFORWARDROW` is a plain C struct where zero is valid.
    let mut row: MIB_IPFORWARDROW = unsafe { std::mem::zeroed() };
    let dest = u32::from_ne_bytes([8, 8, 8, 8]);
    // SAFETY: `row` is a valid writable `MIB_IPFORWARDROW`.
    if unsafe { GetBestRoute(dest, 0, &mut row) } != 0 {
        return None;
    }
    Some(Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes()))
}

/// An IPv4 row's address (in network order in memory) and port (in network order in
/// the low 16 bits).
fn v4(addr: u32, port: u32) -> SocketAddr {
    SocketAddr::from((
        Ipv4Addr::from(addr.to_ne_bytes()),
        u16::from_be(port as u16),
    ))
}

fn v6(addr: [u8; 16], port: u32) -> SocketAddr {
    SocketAddr::from((Ipv6Addr::from(addr), u16::from_be(port as u16)))
}

/// The local addresses of `pid`'s TCP listeners (`tcp`) or UDP sockets, from
/// `GetExtendedTcpTable` (`TCP_TABLE_OWNER_PID_LISTENER`) and `GetExtendedUdpTable`
/// (`UDP_TABLE_OWNER_PID`). IPv4 ones first. `None` when the IPv4 table can't be read;
/// an unreadable IPv6 table is treated as empty.
pub fn sockets_of(pid: u32, tcp: bool) -> Option<Vec<SocketAddr>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    let table = |af: u16| {
        // SAFETY: `buf` and `len` come from `read_table` with matching writable capacity.
        read_table(|buf, len| unsafe {
            if tcp {
                GetExtendedTcpTable(buf, len, 0, af as u32, TCP_TABLE_OWNER_PID_LISTENER, 0)
            } else {
                GetExtendedUdpTable(buf, len, 0, af as u32, UDP_TABLE_OWNER_PID, 0)
            }
        })
    };
    let v4t = table(AF_INET)?;
    // No IPv6 table without IPv6.
    let v6t = table(AF_INET6).unwrap_or_default();
    Some(if tcp {
        tcp_rows(&v4t, &v6t, pid)
    } else {
        udp_rows(&v4t, &v6t, pid)
    })
}

/// Extracts `pid`'s rows from an IPv4/IPv6 owner-PID socket table pair.
macro_rules! owner_rows {
    ($v4t:expr, $v6t:expr, $pid:expr, $t4:ty, $r4:ty, $t6:ty, $r6:ty) => {{
        // SAFETY: the tables' own row types, all integers and byte arrays.
        let r4: &[$r4] = unsafe { table_rows(&$v4t.0, $v4t.1, offset_of!($t4, table)) };
        // SAFETY: the tables' own row types, all integers and byte arrays.
        let r6: &[$r6] = unsafe { table_rows(&$v6t.0, $v6t.1, offset_of!($t6, table)) };
        let mut out: Vec<SocketAddr> = r4
            .iter()
            .filter(|r| r.dwOwningPid == $pid)
            .map(|r| v4(r.dwLocalAddr, r.dwLocalPort))
            .collect();
        out.extend(
            r6.iter()
                .filter(|r| r.dwOwningPid == $pid)
                .map(|r| v6(r.ucLocalAddr, r.dwLocalPort)),
        );
        out
    }};
}

/// `pid`'s rows of the TCP tables (`MIB_TCPTABLE_OWNER_PID`, `MIB_TCP6TABLE_OWNER_PID`).
fn tcp_rows(v4t: &(Vec<u64>, usize), v6t: &(Vec<u64>, usize), pid: u32) -> Vec<SocketAddr> {
    owner_rows!(
        v4t,
        v6t,
        pid,
        MIB_TCPTABLE_OWNER_PID,
        MIB_TCPROW_OWNER_PID,
        MIB_TCP6TABLE_OWNER_PID,
        MIB_TCP6ROW_OWNER_PID
    )
}

/// `pid`'s rows of the UDP tables (`MIB_UDPTABLE_OWNER_PID`, `MIB_UDP6TABLE_OWNER_PID`).
fn udp_rows(v4t: &(Vec<u64>, usize), v6t: &(Vec<u64>, usize), pid: u32) -> Vec<SocketAddr> {
    owner_rows!(
        v4t,
        v6t,
        pid,
        MIB_UDPTABLE_OWNER_PID,
        MIB_UDPROW_OWNER_PID,
        MIB_UDP6TABLE_OWNER_PID,
        MIB_UDP6ROW_OWNER_PID
    )
}

fn keepalive_ms(d: Duration) -> u32 {
    d.as_millis().clamp(1, u128::from(u32::MAX)) as u32
}

/// Turns on TCP keepalive with our timings (SIO_KEEPALIVE_VALS: Windows' default waits
/// two hours before the first probe).
pub fn keepalive(stream: &TcpStream, idle: Duration, every: Duration) -> io::Result<()> {
    use windows_sys::Win32::Networking::WinSock::{SIO_KEEPALIVE_VALS, SOCKET, WSAIoctl};
    #[repr(C)]
    struct Vals {
        onoff: u32,
        time_ms: u32,
        interval_ms: u32,
    }
    let v = Vals {
        onoff: 1,
        time_ms: keepalive_ms(idle),
        interval_ms: keepalive_ms(every),
    };
    let mut ret = 0u32;
    // SAFETY: `v` is an initialized `#[repr(C)] Vals` matching `size_of::<Vals>()`; `ret` is writable.
    let r = unsafe {
        WSAIoctl(
            stream.as_raw_socket() as SOCKET,
            SIO_KEEPALIVE_VALS,
            &v as *const Vals as *const core::ffi::c_void,
            size_of::<Vals>() as u32,
            std::ptr::null_mut(),
            0,
            &mut ret,
            std::ptr::null_mut(),
            None,
        )
    };
    if r != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Asks for receive and send buffers of `bytes` on `sock` (best effort: the system may
/// give less). Windows' default is 64 KB, which a burst from several peers overruns.
pub fn udp_buffers(sock: &UdpSocket, bytes: i32) {
    use windows_sys::Win32::Networking::WinSock::{SO_RCVBUF, SO_SNDBUF, SOL_SOCKET, setsockopt};
    for opt in [SO_RCVBUF, SO_SNDBUF] {
        // SAFETY: `&bytes` is a valid 4-byte `i32` for `setsockopt`.
        unsafe {
            setsockopt(
                sock.as_raw_socket() as usize,
                SOL_SOCKET,
                opt,
                (&bytes as *const i32).cast(),
                4,
            )
        };
    }
}

/// Drains up to `bufs.len()` immediately-available datagrams from `sock` without blocking
/// or mutating socket flags, appending `(base_idx + i, len, from)` to `out`.
///
/// Re-checks `ioctlsocket(FIONREAD)` before each `recv_from` so a blocking UDP socket
/// never blocks if the queued byte count drifts between reads.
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
pub fn recv_batch_nonblocking_with_headroom(
    sock: &UdpSocket,
    bufs: &mut [Vec<u8>],
    base_idx: usize,
    head_pad: usize,
    out: &mut Vec<(usize, usize, SocketAddr)>,
) {
    use windows_sys::Win32::Networking::WinSock::{FIONREAD, SOCKET, ioctlsocket};
    if bufs.is_empty() {
        return;
    }
    let fd = sock.as_raw_socket() as SOCKET;
    for (i, buf) in bufs.iter_mut().enumerate() {
        let Some(slice) = buf.get_mut(head_pad..) else {
            break;
        };
        let mut avail = 0u32;
        // SAFETY: `fd` is a valid socket owned by `sock` and `avail` is writable.
        if unsafe { ioctlsocket(fd, FIONREAD, &mut avail) } != 0 || avail == 0 {
            break;
        }
        match sock.recv_from(slice) {
            Ok((n, from)) => {
                out.push((base_idx + i, n, from));
            }
            Err(_) => break,
        }
    }
}

/// Sends `pkts` (`(payload, destination)`) over `sock`. Returns the number of datagrams
/// accepted by the OS.
pub fn send_batch(sock: &UdpSocket, pkts: &[(&[u8], SocketAddr)]) -> usize {
    super::send_batch_seq(sock, pkts)
}

/// A UDP socket on `ip:port` that every copy on this machine can share (`SO_REUSEADDR`:
/// each gets the broadcasts), with broadcast on. std can't set `SO_REUSEADDR` before bind,
/// so this builds the socket with winsock.
pub fn shared_udp_socket(ip: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, IN_ADDR, INVALID_SOCKET, IPPROTO_UDP, SO_BROADCAST, SO_REUSEADDR, SOCK_DGRAM,
        SOCKADDR, SOCKADDR_IN, SOL_SOCKET, WSADATA, WSAStartup, bind, closesocket, setsockopt,
        socket,
    };
    static WSA_INIT: std::sync::OnceLock<Result<(), i32>> = std::sync::OnceLock::new();
    let wsa = *WSA_INIT.get_or_init(|| {
        // SAFETY: Standard one-time Winsock initialization with a zeroed `WSADATA` out buffer.
        unsafe {
            let mut data: WSADATA = std::mem::zeroed();
            // Returns the error itself (WSAGetLastError isn't usable before it succeeds).
            let ret = WSAStartup(0x0202, &mut data);
            if ret == 0 { Ok(()) } else { Err(ret) }
        }
    });
    if let Err(ret) = wsa {
        return Err(io::Error::from_raw_os_error(ret));
    }
    // SAFETY: Winsock is initialized above; socket is closed on error and transferred into
    // `UdpSocket` on success.
    unsafe {
        let s = socket(AF_INET as i32, SOCK_DGRAM, IPPROTO_UDP);
        if s == INVALID_SOCKET {
            return Err(io::Error::last_os_error());
        }
        let on: i32 = 1;
        for opt in [SO_REUSEADDR, SO_BROADCAST] {
            if setsockopt(s, SOL_SOCKET, opt, &on as *const i32 as *const u8, 4) != 0 {
                let e = io::Error::last_os_error();
                closesocket(s);
                return Err(e);
            }
        }
        let mut addr: SOCKADDR_IN = std::mem::zeroed();
        addr.sin_family = AF_INET;
        addr.sin_port = port.to_be();
        addr.sin_addr = IN_ADDR {
            S_un: std::mem::zeroed(),
        };
        addr.sin_addr.S_un.S_addr = u32::from(ip).to_be();
        if bind(
            s,
            &addr as *const SOCKADDR_IN as *const SOCKADDR,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        ) != 0
        {
            let e = io::Error::last_os_error();
            closesocket(s);
            return Err(e);
        }
        Ok(UdpSocket::from_raw_socket(s as RawSocket))
    }
}

/// Waits up to `timeout` for `listener` to become readable (incoming connection or
/// socket error ready for `accept`). Returns `Ok(true)` if ready, `Ok(false)` on timeout.
pub fn wait_listener_readable(listener: &TcpListener, timeout: Duration) -> io::Result<bool> {
    use windows_sys::Win32::Networking::WinSock::{
        POLLRDNORM, SOCKET, WSAGetLastError, WSAPOLLFD, WSAPoll,
    };
    let deadline = Instant::now().checked_add(timeout);
    let mut pfd = WSAPOLLFD {
        fd: listener.as_raw_socket() as SOCKET,
        events: POLLRDNORM,
        revents: 0,
    };
    loop {
        let ms = match deadline {
            Some(dl) => {
                let remaining = dl.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    0
                } else {
                    remaining.as_millis().clamp(1, i32::MAX as u128) as i32
                }
            }
            None => i32::MAX,
        };
        pfd.revents = 0;
        // SAFETY: `pfd` is a valid stack-allocated `WSAPOLLFD` with count 1.
        let rc = unsafe { WSAPoll(&mut pfd, 1, ms) };
        if rc > 0 {
            return Ok(true);
        }
        if rc == 0 {
            return Ok(false);
        }
        // SAFETY: Called immediately after `WSAPoll` failed on this thread.
        let err = io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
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
/// operations, or `timeout` elapses (`None` waits indefinitely).
pub fn poll_tcp_pair(
    a: &TcpStream,
    want_a: super::PollInterest,
    b: &TcpStream,
    want_b: super::PollInterest,
    timeout: Option<Duration>,
) -> io::Result<(super::PollReady, super::PollReady)> {
    use windows_sys::Win32::Networking::WinSock::{
        POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, POLLWRNORM, SOCKET, WSAGetLastError, WSAPOLLFD,
        WSAPoll,
    };
    let events_of = |w: super::PollInterest| -> i16 {
        let mut e = 0i16;
        if w.read {
            e |= POLLRDNORM;
        }
        if w.write {
            e |= POLLWRNORM;
        }
        e
    };
    let ev_a = events_of(want_a);
    let ev_b = events_of(want_b);
    if ev_a == 0 && ev_b == 0 {
        return Ok((super::PollReady::default(), super::PollReady::default()));
    }
    let mut pfds = [
        WSAPOLLFD {
            fd: 0,
            events: 0,
            revents: 0,
        },
        WSAPOLLFD {
            fd: 0,
            events: 0,
            revents: 0,
        },
    ];
    let mut count = 0usize;
    let idx_a = if ev_a != 0 {
        let i = count;
        if let Some(pfd) = pfds.get_mut(i) {
            *pfd = WSAPOLLFD {
                fd: a.as_raw_socket() as SOCKET,
                events: ev_a,
                revents: 0,
            };
        }
        count += 1;
        Some(i)
    } else {
        None
    };
    let idx_b = if ev_b != 0 {
        let i = count;
        if let Some(pfd) = pfds.get_mut(i) {
            *pfd = WSAPOLLFD {
                fd: b.as_raw_socket() as SOCKET,
                events: ev_b,
                revents: 0,
            };
        }
        count += 1;
        Some(i)
    } else {
        None
    };
    let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
    let decode = |revents: i16, want: super::PollInterest| -> super::PollReady {
        let err = (revents & (POLLERR | POLLHUP | POLLNVAL)) != 0;
        super::PollReady {
            read: (revents & POLLRDNORM) != 0 || (want.read && err),
            write: (revents & POLLWRNORM) != 0 || (want.write && err),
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
                    remaining.as_millis().clamp(1, i32::MAX as u128) as i32
                }
            }
            (Some(_), None) => i32::MAX,
        };
        for pfd in pfds.iter_mut().take(count) {
            pfd.revents = 0;
        }
        // SAFETY: `pfds[..count]` holds `count` valid initialized `WSAPOLLFD` entries.
        let rc = unsafe { WSAPoll(pfds.as_mut_ptr(), count as u32, ms) };
        if rc > 0 {
            let ready_a = idx_a
                .and_then(|i| pfds.get(i))
                .map_or(super::PollReady::default(), |pfd| {
                    decode(pfd.revents, want_a)
                });
            let ready_b = idx_b
                .and_then(|i| pfds.get(i))
                .map_or(super::PollReady::default(), |pfd| {
                    decode(pfd.revents, want_b)
                });
            return Ok((ready_a, ready_b));
        }
        if rc == 0 {
            return Ok((super::PollReady::default(), super::PollReady::default()));
        }
        // SAFETY: Called immediately after `WSAPoll` failed on this thread.
        let err = io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
        if err.kind() == io::ErrorKind::Interrupted {
            if deadline.is_some_and(|dl| Instant::now() >= dl) {
                return Ok((super::PollReady::default(), super::PollReady::default()));
            }
            continue;
        }
        return Err(err);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table as the IP Helper API lays it out: `count`, then `rows` from `rows_at`.
    fn table<R: Copy>(count: u32, rows: &[R], rows_at: usize) -> (Vec<u64>, usize) {
        let len = rows_at + std::mem::size_of_val(rows);
        let mut buf = vec![0u64; len.div_ceil(8)];
        // SAFETY: `buf` is allocated with `len >= rows_at + size_of_val(rows)` bytes.
        unsafe {
            let base = buf.as_mut_ptr().cast::<u8>();
            base.cast::<u32>().write(count);
            std::ptr::copy_nonoverlapping(rows.as_ptr(), base.add(rows_at).cast::<R>(), rows.len());
        }
        (buf, len)
    }

    fn tcp4(ip: [u8; 4], port: u16, pid: u32) -> MIB_TCPROW_OWNER_PID {
        MIB_TCPROW_OWNER_PID {
            dwState: 2,
            dwLocalAddr: u32::from_ne_bytes(ip),
            dwLocalPort: port.to_be() as u32,
            dwRemoteAddr: 0,
            dwRemotePort: 0,
            dwOwningPid: pid,
        }
    }

    fn tcp6(ip: Ipv6Addr, port: u16, pid: u32) -> MIB_TCP6ROW_OWNER_PID {
        MIB_TCP6ROW_OWNER_PID {
            ucLocalAddr: ip.octets(),
            dwLocalScopeId: 0,
            dwLocalPort: port.to_be() as u32,
            ucRemoteAddr: [0; 16],
            dwRemoteScopeId: 0,
            dwRemotePort: 0,
            dwState: 2,
            dwOwningPid: pid,
        }
    }

    fn udp4(ip: [u8; 4], port: u16, pid: u32) -> MIB_UDPROW_OWNER_PID {
        MIB_UDPROW_OWNER_PID {
            dwLocalAddr: u32::from_ne_bytes(ip),
            dwLocalPort: port.to_be() as u32,
            dwOwningPid: pid,
        }
    }

    fn udp6(ip: Ipv6Addr, port: u16, pid: u32) -> MIB_UDP6ROW_OWNER_PID {
        MIB_UDP6ROW_OWNER_PID {
            ucLocalAddr: ip.octets(),
            dwLocalScopeId: 0,
            dwLocalPort: port.to_be() as u32,
            dwOwningPid: pid,
        }
    }

    /// Only our own rows, IPv4 first, addresses and ports out of network order.
    #[test]
    fn socket_tables_give_a_process_its_own_rows() {
        let me = 4242;
        let at4 = offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let at6 = offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
        let r4 = [
            tcp4([127, 0, 0, 1], 1000, me),
            tcp4([10, 1, 2, 3], 1002, me + 1),
            tcp4([0; 4], 1001, me),
        ];
        let r6 = [
            tcp6(Ipv6Addr::LOCALHOST, 1003, me),
            tcp6(Ipv6Addr::UNSPECIFIED, 1004, me + 1),
        ];
        let got = tcp_rows(&table(3, &r4, at4), &table(2, &r6, at6), me);
        assert_eq!(
            got,
            vec![
                SocketAddr::from(([127, 0, 0, 1], 1000)),
                SocketAddr::from(([0, 0, 0, 0], 1001)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, 1003)),
            ]
        );
        let at4 = offset_of!(MIB_UDPTABLE_OWNER_PID, table);
        let at6 = offset_of!(MIB_UDP6TABLE_OWNER_PID, table);
        let r4 = [udp4([192, 168, 1, 5], 27015, me), udp4([0; 4], 1, me + 1)];
        let r6 = [udp6(Ipv6Addr::UNSPECIFIED, 27016, me)];
        let got = udp_rows(&table(2, &r4, at4), &table(1, &r6, at6), me);
        assert_eq!(
            got,
            vec![
                SocketAddr::from(([192, 168, 1, 5], 27015)),
                SocketAddr::from((Ipv6Addr::UNSPECIFIED, 27016))
            ]
        );
    }

    /// A table whose count claims more rows than its bytes hold is read as far as the
    /// bytes go; a short or empty one has none.
    #[test]
    fn short_tables_are_read_only_as_far_as_they_go() {
        let me = 7;
        let at = offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let rows = [tcp4([127, 0, 0, 1], 1, me), tcp4([127, 0, 0, 1], 2, me)];
        let none = (Vec::new(), 0);
        let (buf, len) = table(1000, &rows, at);
        assert_eq!(
            tcp_rows(&(buf.clone(), len), &none, me).len(),
            2,
            "the count is more than the bytes"
        );
        assert_eq!(
            tcp_rows(&(buf.clone(), len - 1), &none, me).len(),
            1,
            "a row cut short isn't read"
        );
        assert_eq!(
            tcp_rows(&(buf.clone(), 3), &none, me).len(),
            0,
            "not even a count"
        );
        assert_eq!(
            tcp_rows(&(buf.clone(), usize::MAX), &none, me).len(),
            2,
            "never past the buffer"
        );
        let (buf, len) = table(1, &rows, at);
        assert_eq!(
            tcp_rows(&(buf, len), &none, me).len(),
            1,
            "no more than the count"
        );
        assert!(tcp_rows(&none, &none, me).is_empty());
        assert!(udp_rows(&none, &none, me).is_empty());
    }

    #[test]
    fn this_pc_has_networks() {
        // Loopback at least, which the API lists too.
        assert!(
            ipv4_networks()
                .iter()
                .any(|(a, _)| Ipv4Addr::from(*a).is_loopback())
        );
    }

    #[test]
    fn read_table_stops_on_permanent_error_or_oversized_hint() {
        use std::cell::Cell;
        let calls = Cell::new(0u32);
        let res = read_table(|_, size| {
            calls.set(calls.get() + 1);
            *size = 1024;
            5 // ERROR_ACCESS_DENIED
        });
        assert!(res.is_none());
        assert_eq!(calls.get(), 1);

        let calls = Cell::new(0u32);
        let res = read_table(|_, size| {
            calls.set(calls.get() + 1);
            *size = MAX_TABLE_BYTES + 8;
            ERROR_INSUFFICIENT_BUFFER
        });
        assert!(res.is_none());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn keepalive_ms_clamps_zero_and_overflow() {
        assert_eq!(keepalive_ms(Duration::ZERO), 1);
        assert_eq!(keepalive_ms(Duration::from_millis(500)), 500);
        assert_eq!(
            keepalive_ms(Duration::from_secs(u64::from(u32::MAX))),
            u32::MAX
        );
    }

    #[test]
    fn recv_batch_nonblocking_drains_zero_one_and_burst_without_blocking() {
        let rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let dst = rx.local_addr().unwrap();
        let src = tx.local_addr().unwrap();

        let mut bufs: Vec<Vec<u8>> = (0..32).map(|_| vec![0u8; 2048]).collect();
        let mut out = Vec::with_capacity(32);

        // 0 queued packets: returns immediately without blocking.
        let t0 = Instant::now();
        recv_batch_nonblocking(&rx, &mut bufs, 0, &mut out);
        assert!(out.is_empty());
        assert!(t0.elapsed() < Duration::from_secs(2));

        // 1 queued packet: drains exactly 1 and stops without blocking.
        tx.send_to(b"hello", dst).unwrap();
        let t0 = Instant::now();
        recv_batch_nonblocking(&rx, &mut bufs, 3, &mut out);
        assert_eq!(out, vec![(3, 5, src)]);
        assert_eq!(&bufs[0][..5], b"hello");
        assert!(t0.elapsed() < Duration::from_secs(2));

        // 16 queued packets of varying sizes: drains all 16 without blocking when empty.
        let sizes = [
            1usize, 7, 13, 32, 64, 128, 255, 512, 777, 1024, 1200, 19, 3, 400, 88, 16,
        ];
        for (i, &sz) in sizes.iter().enumerate() {
            let payload = vec![i as u8; sz];
            tx.send_to(&payload, dst).unwrap();
        }
        out.clear();
        let t0 = Instant::now();
        recv_batch_nonblocking(&rx, &mut bufs, 1, &mut out);
        assert_eq!(out.len(), sizes.len());
        for (i, &(idx, len, from)) in out.iter().enumerate() {
            assert_eq!(idx, 1 + i);
            assert_eq!(len, sizes[i]);
            assert_eq!(from, src);
            assert!(bufs[i][..len].iter().all(|&b| b == i as u8));
        }
        assert!(t0.elapsed() < Duration::from_secs(2));

        // 0-byte datagram followed by a non-empty datagram: both drain without blocking.
        tx.send_to(&[], dst).unwrap();
        tx.send_to(b"after-empty", dst).unwrap();
        out.clear();
        let t0 = Instant::now();
        recv_batch_nonblocking(&rx, &mut bufs, 0, &mut out);
        assert_eq!(out, vec![(0, 0, src), (1, 11, src)]);
        assert_eq!(&bufs[1][..11], b"after-empty");
        assert!(t0.elapsed() < Duration::from_secs(2));

        // Oversized datagram (WSAEMSGSIZE) breaks cleanly without blocking.
        let mut small_bufs = vec![vec![0u8; 4], vec![0u8; 4]];
        tx.send_to(&[0xAB; 32], dst).unwrap();
        out.clear();
        let t0 = Instant::now();
        recv_batch_nonblocking(&rx, &mut small_bufs, 0, &mut out);
        assert!(out.is_empty());
        assert!(t0.elapsed() < Duration::from_secs(2));
    }
}
