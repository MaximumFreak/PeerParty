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

fn send_raw_nonblocking(fd: RawFd, buf: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    // 128 bytes of 8-byte-aligned ancillary storage covers up to MAX_SEND_FDS (8) fds.
    let mut cmsg_buf = [0u64; 16];
    let mut iov = libc::iovec {
        iov_base: buf.as_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;

    if !fds.is_empty() {
        let fds_bytes = std::mem::size_of_val(fds);
        let fds_bytes_u32 = u32::try_from(fds_bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "cmsg fd buffer size overflow")
        })?;
        let space = unsafe { libc::CMSG_SPACE(fds_bytes_u32) } as usize;
        if space > std::mem::size_of_val(&cmsg_buf) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cmsg buffer overflow",
            ));
        }
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;

        let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        if cmsg.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing cmsg header",
            ));
        }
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
/// socket `fd`, matching `launcher/src/host/dmabuf.rs`.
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
    Ready(DmabufHostCaps),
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
            ClientState::Ready(caps) => Some(caps),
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
        let res = self.recv_socket_messages(|r| releases.push(r), |j| rejects.push(j));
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
        while self.pending_off < self.pending_send.len() {
            match send_raw_nonblocking(fd, &self.pending_send[self.pending_off..], &[]) {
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
        self.send_buf[..4].copy_from_slice(&(payload_len as u32).to_le_bytes());

        let fd = self.stream.as_raw_fd();
        let mut sent = 0usize;
        while sent < self.send_buf.len() {
            let chunk_fds = if sent == 0 { fds } else { &[] };
            match send_raw_nonblocking(fd, &self.send_buf[sent..], chunk_fds) {
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if sent == 0 {
                        return Err(e);
                    }
                    self.pending_send.extend_from_slice(&self.send_buf[sent..]);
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
    /// blocking. Returns `Err` and marks the client dead on EOF or fatal socket errors.
    pub(crate) fn try_recv_messages(
        &mut self,
        mut on_release: impl FnMut(DmabufRelease),
        mut on_reject: impl FnMut(DmabufSurfaceReject),
    ) -> io::Result<()> {
        if self.is_dead() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "dmabuf socket closed",
            ));
        }
        while let Some(rel) = self.pending_releases.pop_front() {
            on_release(rel);
        }
        while let Some(rej) = self.pending_rejects.pop_front() {
            on_reject(rej);
        }
        self.recv_socket_messages(on_release, on_reject)
    }

    fn mark_dead(&mut self) {
        self.state = ClientState::Dead;
        self.pending_fds.clear();
        self.pending_releases.clear();
        self.pending_rejects.clear();
    }

    fn recv_socket_messages(
        &mut self,
        mut on_release: impl FnMut(DmabufRelease),
        mut on_reject: impl FnMut(DmabufSurfaceReject),
    ) -> io::Result<()> {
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

        let mut tmp = [0u8; 512];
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
                let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                msg.msg_control = cmsg_buf.as_mut_ptr().cast();
                msg.msg_controllen = std::mem::size_of_val(&cmsg_buf) as _;

                let n = unsafe {
                    libc::recvmsg(fd, &mut msg, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC)
                };
                if n > 0 {
                    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
                    while !cmsg.is_null() {
                        unsafe {
                            if (*cmsg).cmsg_level == libc::SOL_SOCKET
                                && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                            {
                                let hdr_len = libc::CMSG_LEN(0) as usize;
                                #[allow(
                                    clippy::unnecessary_cast,
                                    reason = "cmsg_len width differs between glibc and musl"
                                )]
                                let cmsg_len = (*cmsg).cmsg_len as usize;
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
                    self.recv_buf.extend_from_slice(&tmp[..n as usize]);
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
            while self.recv_buf.len() - consumed >= 4 {
                let b = &self.recv_buf[consumed..consumed + 4];
                let len = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
                if len == 0 || len > MAX_MSG_BYTES {
                    self.recv_buf.clear();
                    self.mark_dead();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid dmabuf frame length",
                    ));
                }
                if self.recv_buf.len() - consumed < 4 + len {
                    break;
                }
                match DmabufMsg::decode(&self.recv_buf[consumed + 4..consumed + 4 + len]) {
                    Some(DmabufMsg::Release(rel)) => on_release(rel),
                    Some(DmabufMsg::HostCaps(caps)) => self.state = ClientState::Ready(caps),
                    Some(DmabufMsg::SurfaceReject(rej)) => on_reject(rej),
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

    #[cfg(test)]
    pub(crate) fn try_recv_releases(
        &mut self,
        on_release: impl FnMut(DmabufRelease),
    ) -> io::Result<()> {
        self.try_recv_messages(on_release, |_| {})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::frame_ring;
    use peerparty_vk_proto::dmabuf::{
        DRM_FORMAT_MOD_LINEAR, DmabufPlane, DmabufSurface, MAX_PLANES,
    };

    fn recv_msg_with_fds(fd: RawFd) -> io::Result<(Vec<u8>, Vec<RawFd>)> {
        let mut buf = [0u8; 4 + MAX_MSG_BYTES];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        let mut cmsg_buf = [0u64; 16];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = std::mem::size_of_val(&cmsg_buf) as _;

        let n = unsafe { libc::recvmsg(fd, &mut msg, 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = n as usize;
        assert!(n >= 4, "missing 4-byte length prefix");
        let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
        assert_eq!(n, 4 + len, "length prefix mismatch");

        let mut fds = Vec::new();
        let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        while !cmsg.is_null() {
            unsafe {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let header_len = libc::CMSG_LEN(0) as usize;
                    #[allow(
                        clippy::unnecessary_cast,
                        reason = "cmsg_len width differs between glibc and musl"
                    )]
                    let cmsg_len = (*cmsg).cmsg_len as usize;
                    if cmsg_len >= header_len {
                        let count = (cmsg_len - header_len) / std::mem::size_of::<RawFd>();
                        let data = libc::CMSG_DATA(cmsg) as *const RawFd;
                        for i in 0..count {
                            fds.push(std::ptr::read_unaligned(data.add(i)));
                        }
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
        Ok((buf[4..4 + len].to_vec(), fds))
    }

    #[test]
    fn send_msg_with_fds_round_trip_over_unix_pair() {
        let (tx, rx) = UnixStream::pair().expect("unix stream pair");
        let mut pipe_fds = [0 as RawFd; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let (pipe_r, pipe_w) = (pipe_fds[0], pipe_fds[1]);

        let mut planes = [DmabufPlane::default(); MAX_PLANES];
        planes[0] = DmabufPlane {
            offset: 0,
            stride: 1280 * 4,
        };
        let surface = DmabufMsg::Surface(DmabufSurface {
            generation: 1,
            width: 1280,
            height: 720,
            vk_format: 44,
            dxgi_format: 87,
            color_space: frame_ring::COLOR_SPACE_SRGB,
            drm_modifier: DRM_FORMAT_MOD_LINEAR,
            plane_count: 1,
            slot_count: 1,
            planes,
            y_flip: false,
        });
        let payload = surface.encode();

        send_msg_with_fds(tx.as_raw_fd(), &payload, &[pipe_r]).expect("send_msg_with_fds");
        let (got_bytes, got_fds) = recv_msg_with_fds(rx.as_raw_fd()).expect("recv_msg_with_fds");
        assert_eq!(DmabufMsg::decode(&got_bytes), Some(surface));
        assert_eq!(got_fds.len(), 1);
        let received_r = got_fds[0];
        assert_ne!(received_r, pipe_r);

        // Verify the transferred fd refers to the same pipe by writing through pipe_w.
        let marker: [u8; 4] = *b"OK42";
        assert_eq!(
            unsafe { libc::write(pipe_w, marker.as_ptr() as *const libc::c_void, marker.len()) },
            4
        );
        let mut read_back = [0u8; 4];
        assert_eq!(
            unsafe {
                libc::read(
                    received_r,
                    read_back.as_mut_ptr() as *mut libc::c_void,
                    read_back.len(),
                )
            },
            4
        );
        assert_eq!(read_back, marker);

        unsafe {
            libc::close(received_r);
            libc::close(pipe_r);
            libc::close(pipe_w);
        }
    }

    #[test]
    fn try_recv_releases_drains_nonblocking_and_coalesced_frames() {
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient {
            stream: client_stream,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };

        let mut got = Vec::new();
        client
            .try_recv_releases(|r| got.push(r))
            .expect("empty recv");
        assert!(got.is_empty());

        let r0 = DmabufRelease {
            generation: 3,
            slot: 0,
        };
        let r1 = DmabufRelease {
            generation: 3,
            slot: 2,
        };
        let caps = DmabufHostCaps {
            device_uuid: [0xaa; 16],
            driver_uuid: [0xbb; 16],
            supports_modifiers: true,
            formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
                vk_format: 44,
                modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
            }],
        };
        let rej = DmabufSurfaceReject {
            generation: 3,
            force_linear: true,
        };
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::HostCaps(caps.clone()).encode(),
            &[],
        )
        .expect("host send caps");
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::Release(r0).encode(),
            &[],
        )
        .expect("host send r0");
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::SurfaceReject(rej).encode(),
            &[],
        )
        .expect("host send rej");
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::Release(r1).encode(),
            &[],
        )
        .expect("host send r1");

        let mut rejects = Vec::new();
        client
            .try_recv_messages(|r| got.push(r), |j| rejects.push(j))
            .expect("recv messages");
        assert_eq!(client.host_caps(), Some(&caps));
        assert_eq!(got, vec![r0, r1]);
        assert_eq!(rejects, vec![rej]);
        got.clear();
        client.try_recv_releases(|r| got.push(r)).expect("drained");
        assert!(got.is_empty());
    }

    #[test]
    fn send_msg_preserves_framing_across_wouldblock_and_pending_flush() {
        use peerparty_vk_proto::dmabuf::DmabufFrame;
        use std::io::Read;

        let (client_stream, mut host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        // Shrink SO_SNDBUF so we can deterministically hit WouldBlock on the nonblocking socket.
        let sndbuf: libc::c_int = 4096;
        unsafe {
            libc::setsockopt(
                client_stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&sndbuf as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }

        let mut client = DmabufClient {
            stream: client_stream,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };

        let mut sent_seqs = Vec::new();
        let mut hit_wouldblock = false;
        for seq in 0..4096u32 {
            let msg = DmabufMsg::Frame(DmabufFrame {
                generation: 1,
                slot: (seq % 3) as u8,
                has_sync_fd: false,
                seq,
            });
            match client.send_msg(&msg, &[]) {
                Ok(()) => sent_seqs.push(seq),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    hit_wouldblock = true;
                    break;
                }
                Err(e) => panic!("unexpected send error: {e}"),
            }
        }
        assert!(hit_wouldblock, "expected WouldBlock when send buffer fills");
        assert!(!client.is_dead(), "WouldBlock must not mark client dead");

        // Drain the host side and verify every accepted frame decodes intact without framing corruption.
        host_stream.set_nonblocking(true).expect("host nonblocking");
        let mut raw = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            match host_stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("host read error: {e}"),
            }
        }

        // Now that space is freed, sending another message must flush any pending remainder first.
        let final_seq = 9999u32;
        let final_msg = DmabufMsg::Frame(DmabufFrame {
            generation: 1,
            slot: 1,
            has_sync_fd: false,
            seq: final_seq,
        });
        client.send_msg(&final_msg, &[]).expect("send after drain");
        sent_seqs.push(final_seq);

        loop {
            match host_stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("host read error: {e}"),
            }
        }

        let mut off = 0usize;
        let mut decoded_seqs = Vec::new();
        while off < raw.len() {
            let len = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
            let payload = &raw[off + 4..off + 4 + len];
            match DmabufMsg::decode(payload) {
                Some(DmabufMsg::Frame(f)) => decoded_seqs.push(f.seq),
                other => panic!("unexpected or corrupt frame: {other:?}"),
            }
            off += 4 + len;
        }
        assert_eq!(decoded_seqs, sent_seqs);
    }

    #[test]
    fn detects_dead_socket_on_eof_and_send_error() {
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient {
            stream: client_stream,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };

        drop(host_stream);
        assert!(client.try_recv_releases(|_| {}).is_err());
        assert!(client.is_dead());
        assert!(
            client
                .send_msg(&DmabufMsg::Hello(DmabufHello { pid: 1, slot: 0 }), &[])
                .is_err()
        );

        let (client_stream2, host_stream2) = UnixStream::pair().expect("unix stream pair");
        client_stream2.set_nonblocking(true).expect("nonblocking");
        let mut client2 = DmabufClient {
            stream: client_stream2,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };
        drop(host_stream2);
        assert!(
            client2
                .send_msg(&DmabufMsg::Hello(DmabufHello { pid: 1, slot: 0 }), &[])
                .is_err()
        );
        assert!(client2.is_dead());
    }

    #[test]
    fn try_recv_messages_drains_burst_exceeding_recv_buf_without_truncation() {
        use std::io::Write;

        let (client_stream, mut host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient {
            stream: client_stream,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };

        // 300 Release frames (~6.3 KiB) exceed MAX_RECV_BUF (4096) and must all arrive intact.
        // Write as one coalesced buffer so Linux AF_UNIX per-sendmsg sk_buff accounting does not
        // fill the default socket buffer before the client drains it.
        let expected: Vec<DmabufRelease> = (0..300u32)
            .map(|i| DmabufRelease {
                generation: i + 1,
                slot: (i % 3) as u8,
            })
            .collect();
        let mut wire = Vec::with_capacity(expected.len() * 21);
        for &rel in &expected {
            let payload = DmabufMsg::Release(rel).encode();
            wire.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            wire.extend_from_slice(&payload);
        }
        assert!(wire.len() > MAX_RECV_BUF);
        host_stream.write_all(&wire).expect("host write burst");

        let mut got = Vec::new();
        client
            .try_recv_releases(|r| got.push(r))
            .expect("drain burst");
        assert_eq!(got, expected);
        assert!(!client.is_dead());
    }

    #[test]
    fn try_recv_messages_marks_dead_on_invalid_frame_length() {
        use std::io::Write;

        let (client_stream, mut host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient {
            stream: client_stream,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };

        host_stream
            .write_all(&0u32.to_le_bytes())
            .expect("write zero length");
        let err = client
            .try_recv_releases(|_| {})
            .expect_err("zero length must error");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(client.is_dead());
    }

    #[test]
    fn try_recv_messages_maps_pace_ring_over_scm_rights() {
        use std::fs::OpenOptions;

        let path = std::env::temp_dir().join(format!("peerparty-ipc-pace-{}", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("create ring file");
        file.set_len(4096).expect("size ring file");
        let host_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(host_ptr, libc::MAP_FAILED);
        let host_hdr = unsafe {
            frame_ring::RingHeader::from_raw(host_ptr as *const u8, frame_ring::BLOCK_SIZE)
        }
        .expect("host header");
        host_hdr.init();
        host_hdr.set_sync_divisor(2);

        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient {
            stream: client_stream,
            recv_buf: Vec::new(),
            pending_fds: VecDeque::new(),
            pending_releases: VecDeque::new(),
            pending_rejects: VecDeque::new(),
            send_buf: Vec::new(),
            pending_send: Vec::new(),
            pending_off: 0,
            state: ClientState::Connecting,
            pace_ring: None,
        };

        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::PaceRing.encode(),
            &[file.as_raw_fd()],
        )
        .expect("send pace ring");

        client
            .try_recv_messages(|_| {}, |_| {})
            .expect("recv pace ring");
        let pace = client.pace_ring().expect("mapped pace ring");
        assert_eq!(pace.header().sync_divisor(), 2);
        host_hdr.presented();
        assert_eq!(
            pace.header()
                .presents
                .load(std::sync::atomic::Ordering::Acquire),
            1
        );

        unsafe {
            libc::munmap(host_ptr, 4096);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wait_for_host_caps_receives_caps_and_handles_timeout_and_eof() {
        let caps = DmabufHostCaps {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            supports_modifiers: true,
            formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
                vk_format: 44,
                modifiers: vec![0x0100_0000_0000_0004, DRM_FORMAT_MOD_LINEAR],
            }],
        };

        // 1. Peer sends HostCaps after a brief delay -> wait_for_host_caps wakes immediately.
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let caps_to_send = caps.clone();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            send_msg_with_fds(
                host_stream.as_raw_fd(),
                &DmabufMsg::HostCaps(caps_to_send).encode(),
                &[],
            )
            .expect("host send caps");
            host_stream
        });

        let started = Instant::now();
        client.wait_for_host_caps(Duration::from_millis(500));
        let elapsed = started.elapsed();
        assert_eq!(client.host_caps(), Some(&caps));
        assert!(!client.is_dead());
        assert!(
            elapsed < Duration::from_millis(350),
            "expected early wakeup, took {elapsed:?}"
        );

        // Already-ready client returns immediately on subsequent calls.
        let started_ready = Instant::now();
        client.wait_for_host_caps(Duration::from_millis(500));
        assert!(started_ready.elapsed() < Duration::from_millis(50));
        let _host_stream = sender.join().expect("sender thread");

        // 2. No reply within timeout -> returns cleanly with host_caps() == None and stays alive.
        let (client_stream, _host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        client.wait_for_host_caps(Duration::from_millis(30));
        assert!(client.host_caps().is_none());
        assert!(!client.is_dead());

        // 3. Peer closes socket (EOF) -> returns immediately and marks client dead.
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        drop(host_stream);
        let started_eof = Instant::now();
        client.wait_for_host_caps(Duration::from_millis(500));
        assert!(client.is_dead());
        assert!(client.host_caps().is_none());
        assert!(
            started_eof.elapsed() < Duration::from_millis(250),
            "expected immediate EOF exit"
        );
    }

    #[test]
    fn wait_for_host_caps_preserves_releases_and_rejects_for_next_drain() {
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);

        let rel0 = DmabufRelease {
            generation: 1,
            slot: 2,
        };
        let rej0 = DmabufSurfaceReject {
            generation: 1,
            force_linear: true,
        };
        let caps = DmabufHostCaps {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            supports_modifiers: true,
            formats: vec![],
        };
        let rel1 = DmabufRelease {
            generation: 2,
            slot: 0,
        };

        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::Release(rel0).encode(),
            &[],
        )
        .expect("send rel0");
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::SurfaceReject(rej0).encode(),
            &[],
        )
        .expect("send rej0");
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::HostCaps(caps.clone()).encode(),
            &[],
        )
        .expect("send caps");
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::Release(rel1).encode(),
            &[],
        )
        .expect("send rel1");

        client.wait_for_host_caps(Duration::from_millis(100));
        assert_eq!(client.host_caps(), Some(&caps));

        let mut got_releases = Vec::new();
        let mut got_rejects = Vec::new();
        client
            .try_recv_messages(|r| got_releases.push(r), |j| got_rejects.push(j))
            .expect("drain preserved messages");
        assert_eq!(got_releases, vec![rel0, rel1]);
        assert_eq!(got_rejects, vec![rej0]);

        // Subsequent drain must not redeliver buffered messages.
        got_releases.clear();
        got_rejects.clear();
        client
            .try_recv_messages(|r| got_releases.push(r), |j| got_rejects.push(j))
            .expect("empty second drain");
        assert!(got_releases.is_empty());
        assert!(got_rejects.is_empty());
    }

    #[test]
    fn try_recv_messages_fails_closed_on_excess_missing_fd_or_corrupt_payload() {
        use std::io::Write;

        // 1. Unexpected excess fd attached to a 0-fd Release message must fail closed.
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let mut pipe_fds = [-1 as RawFd; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let rel = DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: 0,
        });
        send_msg_with_fds(host_stream.as_raw_fd(), &rel.encode(), &[pipe_fds[0]])
            .expect("send release with stray fd");
        unsafe {
            libc::close(pipe_fds[0]);
            libc::close(pipe_fds[1]);
        }
        let err = client
            .try_recv_releases(|_| {})
            .expect_err("excess fd must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(client.is_dead());

        // 2. PaceRing without an attached fd must fail closed.
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        send_msg_with_fds(host_stream.as_raw_fd(), &DmabufMsg::PaceRing.encode(), &[])
            .expect("send pace ring without fd");
        let err = client
            .try_recv_releases(|_| {})
            .expect_err("pace ring missing fd must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(client.is_dead());

        // 3. Undecodable payload must fail closed instead of being silently ignored.
        let (client_stream, mut host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let garbage = *b"BAD!garbage!";
        host_stream
            .write_all(&(garbage.len() as u32).to_le_bytes())
            .expect("write len");
        host_stream.write_all(&garbage).expect("write garbage");
        let err = client
            .try_recv_releases(|_| {})
            .expect_err("corrupt payload must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(client.is_dead());
    }
}
