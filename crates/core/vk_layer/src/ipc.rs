//! Non-blocking Unix domain socket IPC client for PeerParty's native Linux Vulkan
//! DMA-BUF capture layer. Sends `DmabufMsg` payloads with `SCM_RIGHTS` file descriptors
//! to the Linux host compositor and drains `DmabufMsg::Release` replies without blocking.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use peerparty_protocol::env;
use peerparty_vk_proto::dmabuf::{
    DmabufHello, DmabufHostCaps, DmabufMsg, DmabufRelease, DmabufSurfaceReject, MAX_MSG_BYTES,
};

use crate::pace::PaceRing;

const MAX_SEND_FDS: usize = 8;
const MAX_PENDING_FDS: usize = 16;
const MAX_RECV_BUF: usize = 4096;

pub(crate) enum DmabufEvent {
    Release(DmabufRelease),
    SurfaceReject(DmabufSurfaceReject),
}

fn send_raw_nonblocking(fd: RawFd, buf: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    // 128 bytes of 8-byte-aligned ancillary storage covers up to MAX_SEND_FDS (8) fds.
    let mut cmsg_buf = [0u64; 16];
    let mut iov = libc::iovec {
        iov_base: buf.as_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    // SAFETY: `libc::msghdr` is plain-old-data and valid as all zeroes before setting fields.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;

    if !fds.is_empty() {
        let fds_bytes = std::mem::size_of_val(fds);
        let fds_bytes_u32 = u32::try_from(fds_bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "cmsg fd buffer size overflow")
        })?;
        // SAFETY: `fds_bytes_u32` is a bounded byte count for `fds`.
        let space = unsafe { libc::CMSG_SPACE(fds_bytes_u32) } as usize;
        if space > std::mem::size_of_val(&cmsg_buf) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cmsg buffer overflow",
            ));
        }
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;

        // SAFETY: `msg.msg_control` points to `cmsg_buf` with `space` bytes available.
        let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        if cmsg.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing cmsg header",
            ));
        }
        // SAFETY: `cmsg` is non-null and `space <= size_of_val(&cmsg_buf)` covers `fds_bytes`.
        unsafe {
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(fds_bytes_u32) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr() as *const u8,
                libc::CMSG_DATA(cmsg),
                fds_bytes,
            );
        }
    }

    loop {
        // SAFETY: `fd` is a live Unix socket and `msg` references valid stack buffers for the call.
        let n = unsafe { libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short sendmsg"));
        }
        return Ok(n as usize);
    }
}

/// Sends a 4-byte LE length-prefixed `payload` along with `fds` via `SCM_RIGHTS` over Unix
/// socket `fd`, matching `crates/app/host/src/compositor/surface/` DMA-BUF framing.
///
/// Uses `MSG_NOSIGNAL` so a closed host socket never delivers `SIGPIPE` to the game.
#[cfg(test)]
pub(crate) fn send_msg_with_fds(fd: RawFd, payload: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_RECV_BUF || fds.len() > MAX_SEND_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid dmabuf payload or fd count",
        ));
    }

    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);

    let mut sent = 0usize;
    while sent < frame.len() {
        let chunk_fds = if sent == 0 { fds } else { &[] };
        sent += send_raw_nonblocking(fd, &frame[sent..], chunk_fds)?;
    }
    Ok(())
}

/// Connection lifecycle of `DmabufClient`.
enum ClientState {
    /// Connected to the host socket, awaiting `DmabufMsg::HostCaps`.
    Connecting,
    /// Received `DmabufMsg::HostCaps`; ready for tiled modifier negotiation.
    Ready(Arc<DmabufHostCaps>),
    /// Socket hit EOF or a fatal I/O error.
    Dead,
}

/// Non-blocking Unix socket client connected to the host compositor's DMA-BUF socket.
pub(crate) struct DmabufClient {
    stream: UnixStream,
    recv_buf: Vec<u8>,
    pending_fds: VecDeque<OwnedFd>,
    pending_releases: VecDeque<DmabufRelease>,
    pending_rejects: VecDeque<DmabufSurfaceReject>,
    send_buf: Vec<u8>,
    pending_send: Vec<u8>,
    pending_off: usize,
    state: ClientState,
    pace_ring: Option<Arc<PaceRing>>,
}

impl DmabufClient {
    /// Connects to `PEERPARTY_DMABUF_SOCK` and sends the initial `DmabufMsg::Hello`.
    /// Returns `None` if the env var is unset or the host socket is unavailable.
    pub(crate) fn connect() -> Option<Self> {
        let sock_path = std::env::var(env::DMABUF_SOCK).ok()?;
        if sock_path.trim().is_empty() {
            return None;
        }
        let stream = UnixStream::connect(&sock_path).ok()?;
        stream.set_nonblocking(true).ok()?;

        let slot = std::env::var(env::PLAYER_SLOT)
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let hello = DmabufMsg::Hello(DmabufHello {
            pid: std::process::id(),
            slot,
        });
        let mut client = Self {
            stream,
            recv_buf: Vec::with_capacity(256),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::with_capacity(4 + 128),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };
        client.send_msg(&hello, &[]).ok()?;
        Some(client)
    }

    pub(crate) fn is_dead(&self) -> bool {
        matches!(self.state, ClientState::Dead)
    }

    pub(crate) fn host_caps(&self) -> Option<&DmabufHostCaps> {
        match &self.state {
            ClientState::Ready(caps) => Some(caps.as_ref()),
            ClientState::Connecting | ClientState::Dead => None,
        }
    }

    pub(crate) fn host_caps_arc(&self) -> Option<Arc<DmabufHostCaps>> {
        match &self.state {
            ClientState::Ready(caps) => Some(Arc::clone(caps)),
            ClientState::Connecting | ClientState::Dead => None,
        }
    }

    pub(crate) fn pace_ring(&self) -> Option<Arc<PaceRing>> {
        self.pace_ring.clone()
    }

    pub(crate) fn raw_fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    #[cfg(test)]
    pub(crate) fn from_stream(stream: UnixStream) -> Self {
        Self {
            stream,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        }
    }

    fn recv_into_pending(&mut self) -> io::Result<()> {
        let mut releases = Vec::new();
        let mut rejects = Vec::new();
        let res = self.recv_socket_messages(|ev| match ev {
            DmabufEvent::Release(r) => releases.push(r),
            DmabufEvent::SurfaceReject(j) => rejects.push(j),
        });
        if res.is_ok() {
            self.pending_releases.extend(releases);
            self.pending_rejects.extend(rejects);
        }
        res
    }

    /// Briefly waits (bounded to `timeout`, one-time during first swapchain setup) for
    /// the host's `DmabufMsg::HostCaps` reply so tiled DRM modifiers can be negotiated.
    /// Any `Release` or `SurfaceReject` messages arriving during this wait are buffered
    /// and delivered on the next [`Self::try_recv_messages`] call so sibling swapchains
    /// never lose replies.
    pub(crate) fn wait_for_host_caps(&mut self, timeout: Duration) {
        if self.host_caps().is_some() || self.is_dead() {
            return;
        }
        if self.recv_into_pending().is_err()
            || self.host_caps().is_some()
            || self.is_dead()
            || timeout.is_zero()
        {
            return;
        }
        let Some(deadline) = Instant::now().checked_add(timeout) else {
            return;
        };
        let fd = self.stream.as_raw_fd();
        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            if rem.is_zero() {
                break;
            }
            let wait_ms = rem.as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut events = libc::POLLIN;
            if self.pending_off < self.pending_send.len() {
                events |= libc::POLLOUT;
            }
            let mut pfd = libc::pollfd {
                fd,
                events,
                revents: 0,
            };
            // SAFETY: `pfd` is a valid single-element `pollfd` array for the open socket `fd`.
            let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if rc == 0 {
                break;
            }
            if self.recv_into_pending().is_err()
                || self.host_caps().is_some()
                || self.is_dead()
                || (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
            {
                break;
            }
        }
    }

    fn flush_pending(&mut self) -> io::Result<()> {
        if self.is_dead() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "dmabuf socket closed",
            ));
        }
        let fd = self.stream.as_raw_fd();
        while let Some(rem) = self.pending_send.get(self.pending_off..)
            && !rem.is_empty()
        {
            match send_raw_nonblocking(fd, rem, &[]) {
                Ok(n) => self.pending_off += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                Err(e) => {
                    self.mark_dead();
                    self.pending_send.clear();
                    self.pending_off = 0;
                    return Err(e);
                }
            }
        }
        self.pending_send.clear();
        self.pending_off = 0;
        Ok(())
    }

    /// Encodes and sends `msg` with optional `SCM_RIGHTS` file descriptors.
    ///
    /// Preserves 4-byte length-prefixed framing on non-blocking `WouldBlock`: if `WouldBlock`
    /// occurs before any bytes are written, returns `Err(WouldBlock)` without touching the
    /// stream; if `WouldBlock` occurs mid-frame after `sent > 0`, buffers the remainder to be
    /// flushed before the next frame.
    pub(crate) fn send_msg(&mut self, msg: &DmabufMsg, fds: &[RawFd]) -> io::Result<()> {
        self.flush_pending()?;

        self.send_buf.clear();
        self.send_buf.extend_from_slice(&[0u8; 4]);
        msg.encode_into(&mut self.send_buf);
        let payload_len = self.send_buf.len() - 4;
        if payload_len == 0 || payload_len > MAX_MSG_BYTES || fds.len() > MAX_SEND_FDS {
            self.send_buf.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid dmabuf payload or fd count",
            ));
        }
        if let Some(hdr) = self.send_buf.get_mut(..4) {
            hdr.copy_from_slice(&(payload_len as u32).to_le_bytes());
        }

        let fd = self.stream.as_raw_fd();
        let mut sent = 0usize;
        while let Some(rem) = self.send_buf.get(sent..)
            && !rem.is_empty()
        {
            let chunk_fds = if sent == 0 { fds } else { &[] };
            match send_raw_nonblocking(fd, rem, chunk_fds) {
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if sent == 0 {
                        return Err(e);
                    }
                    self.pending_send.extend_from_slice(rem);
                    self.pending_off = 0;
                    return Ok(());
                }
                Err(e) => {
                    self.mark_dead();
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Drains any pending host replies (`Release`, `HostCaps`, `SurfaceReject`) without
    /// blocking, delivering events through a single callback so callers can mutably borrow
    /// shared state without intermediate buffering. Returns `Err` and marks the client dead
    /// on EOF or fatal socket errors.
    pub(crate) fn try_recv_events(
        &mut self,
        mut on_event: impl FnMut(DmabufEvent),
    ) -> io::Result<()> {
        if self.is_dead() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "dmabuf socket closed",
            ));
        }
        while let Some(rel) = self.pending_releases.pop_front() {
            on_event(DmabufEvent::Release(rel));
        }
        while let Some(rej) = self.pending_rejects.pop_front() {
            on_event(DmabufEvent::SurfaceReject(rej));
        }
        self.recv_socket_messages(on_event)
    }

    /// Drains any pending host replies (`Release`, `HostCaps`, `SurfaceReject`) without
    /// blocking. Returns `Err` and marks the client dead on EOF or fatal socket errors.
    #[cfg(test)]
    pub(crate) fn try_recv_messages(
        &mut self,
        mut on_release: impl FnMut(DmabufRelease),
        mut on_reject: impl FnMut(DmabufSurfaceReject),
    ) -> io::Result<()> {
        self.try_recv_events(|ev| match ev {
            DmabufEvent::Release(rel) => on_release(rel),
            DmabufEvent::SurfaceReject(rej) => on_reject(rej),
        })
    }

    fn mark_dead(&mut self) {
        self.state = ClientState::Dead;
        self.pending_fds.clear();
        self.pending_releases.clear();
        self.pending_rejects.clear();
    }

    fn recv_socket_messages(&mut self, mut on_event: impl FnMut(DmabufEvent)) -> io::Result<()> {
        if self.is_dead() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "dmabuf socket closed",
            ));
        }
        if let Err(e) = self.flush_pending()
            && e.kind() != io::ErrorKind::WouldBlock
        {
            return Err(e);
        }

        let mut tmp = [0u8; 2048];
        let mut cmsg_buf = [0u64; 16];
        let fd = self.stream.as_raw_fd();
        loop {
            let mut hit_would_block = false;
            loop {
                let room = MAX_RECV_BUF.saturating_sub(self.recv_buf.len());
                if room == 0 {
                    break;
                }
                let want = tmp.len().min(room);
                let mut iov = libc::iovec {
                    iov_base: tmp.as_mut_ptr().cast(),
                    iov_len: want,
                };
                // SAFETY: `libc::msghdr` is plain-old-data and valid as all zeroes before setting fields.
                let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                msg.msg_control = cmsg_buf.as_mut_ptr().cast();
                msg.msg_controllen = std::mem::size_of_val(&cmsg_buf) as _;

                // SAFETY: `fd` is a live Unix socket and `msg` points to valid stack buffers.
                let n = unsafe {
                    libc::recvmsg(fd, &mut msg, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC)
                };
                if n > 0 {
                    // SAFETY: `msg` was just populated by `recvmsg` with valid control buffer bounds.
                    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
                    while !cmsg.is_null() {
                        // SAFETY: `cmsg` is a valid control header within `cmsg_buf`; non-negative received fds are owned here.
                        unsafe {
                            if (*cmsg).cmsg_level == libc::SOL_SOCKET
                                && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                            {
                                let hdr_len = libc::CMSG_LEN(0) as usize;
                                let cmsg_len =
                                    peerparty_vk_proto::dmabuf::cmsg_len_usize((*cmsg).cmsg_len);
                                if cmsg_len >= hdr_len {
                                    let count = (cmsg_len - hdr_len) / std::mem::size_of::<RawFd>();
                                    let data = libc::CMSG_DATA(cmsg) as *const RawFd;
                                    for i in 0..count {
                                        let raw = std::ptr::read_unaligned(data.add(i));
                                        if raw >= 0 {
                                            self.pending_fds.push_back(OwnedFd::from_raw_fd(raw));
                                        }
                                    }
                                }
                            }
                            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
                        }
                    }
                    if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
                        self.mark_dead();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "dmabuf recvmsg control data truncated",
                        ));
                    }
                    if self.pending_fds.len() > MAX_PENDING_FDS {
                        self.mark_dead();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "dmabuf recvmsg exceeded max pending fds",
                        ));
                    }
                    if let Some(chunk) = tmp.get(..n as usize) {
                        self.recv_buf.extend_from_slice(chunk);
                    }
                } else if n == 0 {
                    self.mark_dead();
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "dmabuf host disconnected",
                    ));
                } else {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if err.kind() == io::ErrorKind::WouldBlock {
                        hit_would_block = true;
                        break;
                    }
                    self.mark_dead();
                    return Err(err);
                }
            }

            let mut consumed = 0usize;
            while let Some(hdr) = consumed
                .checked_add(4)
                .and_then(|end| self.recv_buf.get(consumed..end))
            {
                let Ok(hdr_arr) = <[u8; 4]>::try_from(hdr) else {
                    break;
                };
                let len = u32::from_le_bytes(hdr_arr) as usize;
                if len == 0 || len > MAX_MSG_BYTES {
                    self.recv_buf.clear();
                    self.mark_dead();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid dmabuf frame length",
                    ));
                }
                let Some(payload) = self.recv_buf.get(consumed + 4..consumed + 4 + len) else {
                    break;
                };
                match DmabufMsg::decode(payload) {
                    Some(DmabufMsg::Release(rel)) => on_event(DmabufEvent::Release(rel)),
                    Some(DmabufMsg::HostCaps(caps)) => {
                        self.state = ClientState::Ready(Arc::new(caps));
                    }
                    Some(DmabufMsg::SurfaceReject(rej)) => {
                        on_event(DmabufEvent::SurfaceReject(rej));
                    }
                    Some(DmabufMsg::PaceRing) => {
                        let Some(ring_fd) = self.pending_fds.pop_front() else {
                            self.recv_buf.clear();
                            self.mark_dead();
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "dmabuf pace ring missing fd",
                            ));
                        };
                        if let Some(ring) = PaceRing::from_fd(ring_fd) {
                            self.pace_ring = Some(Arc::new(ring));
                        }
                    }
                    Some(other) => {
                        for _ in 0..other.expected_fds() {
                            if self.pending_fds.pop_front().is_none() {
                                self.recv_buf.clear();
                                self.mark_dead();
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    "dmabuf missing expected fds",
                                ));
                            }
                        }
                    }
                    None => {
                        self.recv_buf.clear();
                        self.mark_dead();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid dmabuf message",
                        ));
                    }
                }
                consumed += 4 + len;
            }
            if consumed == self.recv_buf.len() {
                self.recv_buf.clear();
                if !self.pending_fds.is_empty() {
                    self.mark_dead();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "dmabuf unexpected excess fds",
                    ));
                }
            } else if consumed > 0 {
                self.recv_buf.drain(..consumed);
            }
            if hit_would_block || consumed == 0 {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "ipc_tests.rs"]
mod tests;
