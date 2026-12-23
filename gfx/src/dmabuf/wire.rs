//! Unix domain socket length-prefixed framing and `SCM_RIGHTS` fd passing for DMA-BUF IPC.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

use peerparty_vk_proto::dmabuf::{DmabufMsg, MAX_MSG_BYTES};

pub(super) const MAX_WIRE_PAYLOAD: usize = 4096;
pub(super) const MAX_WIRE_FDS: usize = 16;
/// 256 bytes of 8-byte-aligned stack storage for `SCM_RIGHTS` control messages
/// (accommodates `MAX_WIRE_FDS + 4` file descriptors without heap allocation).
const CMSG_CAP_WORDS: usize = 32;

#[cfg(test)]
fn send_msg_with_fds_flags(
    fd: RawFd,
    payload: &[u8],
    fds: &[RawFd],
    flags: libc::c_int,
) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_WIRE_PAYLOAD || fds.len() > MAX_WIRE_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dmabuf message out of bounds",
        ));
    }
    let len_bytes = (payload.len() as u32).to_le_bytes();
    let total = 4 + payload.len();

    let fds_bytes = std::mem::size_of_val(fds);
    let cmsg_space = if fds.is_empty() {
        0
    } else {
        // SAFETY: `CMSG_SPACE` is a pure size calculation for `fds_bytes` (bounded by `MAX_WIRE_FDS`).
        unsafe { libc::CMSG_SPACE(fds_bytes as u32) as usize }
    };
    let mut ctrl = [0u64; CMSG_CAP_WORDS];
    if cmsg_space > std::mem::size_of_val(&ctrl) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dmabuf cmsg overflow",
        ));
    }

    let mut sent = 0usize;
    while sent < total {
        let mut iovs = [
            libc::iovec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            },
            libc::iovec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            },
        ];
        let iovlen = if sent < 4 {
            iovs[0] = libc::iovec {
                iov_base: len_bytes[sent..].as_ptr() as *mut libc::c_void,
                iov_len: 4 - sent,
            };
            iovs[1] = libc::iovec {
                iov_base: payload.as_ptr() as *mut libc::c_void,
                iov_len: payload.len(),
            };
            2
        } else {
            let off = sent - 4;
            iovs[0] = libc::iovec {
                iov_base: payload[off..].as_ptr() as *mut libc::c_void,
                iov_len: payload.len() - off,
            };
            1
        };
        // SAFETY: `libc::msghdr` is a plain C struct where all-zeroes is a valid initial state.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = iovs.as_mut_ptr();
        msg.msg_iovlen = iovlen;

        if sent == 0 && !fds.is_empty() {
            msg.msg_control = ctrl.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_space as _;
            // SAFETY: `msg.msg_control` points to `cmsg_space` bytes of aligned `ctrl` storage.
            let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
            if cmsg.is_null() {
                return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
            }
            // SAFETY: `cmsg` is valid and `ctrl` was sized with `CMSG_SPACE(fds_bytes)` above.
            unsafe {
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(fds_bytes as u32) as _;
                std::ptr::copy_nonoverlapping(
                    fds.as_ptr().cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    fds_bytes,
                );
            }
        }

        // SAFETY: `msg` and its referenced `iovs`/`ctrl` buffers live for the duration of `sendmsg`.
        let n = unsafe { libc::sendmsg(fd, &msg, flags) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "sendmsg wrote 0 bytes",
            ));
        }
        sent += n as usize;
    }
    Ok(())
}

/// Sends a length-framed payload with optional `SCM_RIGHTS` file descriptors over `fd`.
#[cfg(test)]
pub fn send_msg_with_fds(fd: RawFd, payload: &[u8], fds: &[RawFd]) -> io::Result<()> {
    send_msg_with_fds_flags(fd, payload, fds, libc::MSG_NOSIGNAL)
}

fn send_raw_nonblocking(fd: RawFd, buf: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    if fds.len() > MAX_WIRE_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dmabuf fd count out of bounds",
        ));
    }
    let mut iov = libc::iovec {
        iov_base: buf.as_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    // SAFETY: `libc::msghdr` is a plain C struct where all-zeroes is a valid initial state.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;

    let mut ctrl = [0u64; CMSG_CAP_WORDS];
    if !fds.is_empty() {
        let fds_bytes = std::mem::size_of_val(fds);
        // SAFETY: `CMSG_SPACE` is a pure size calculation for `fds_bytes` (bounded by `MAX_WIRE_FDS`).
        let cmsg_space = unsafe { libc::CMSG_SPACE(fds_bytes as u32) as usize };
        if cmsg_space > std::mem::size_of_val(&ctrl) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "dmabuf cmsg overflow",
            ));
        }
        msg.msg_control = ctrl.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_space as _;
        // SAFETY: `msg.msg_control` points to `cmsg_space` bytes of aligned `ctrl` storage.
        let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        // SAFETY: `cmsg` is valid and `ctrl` was sized with `CMSG_SPACE(fds_bytes)` above.
        unsafe {
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(fds_bytes as u32) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                fds_bytes,
            );
        }
    }

    loop {
        // SAFETY: `msg`, `iov`, and `ctrl` remain valid for the duration of `sendmsg`.
        let n = unsafe { libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "sendmsg wrote 0 bytes",
            ));
        }
        return Ok(n as usize);
    }
}

/// Non-blocking length-prefixed sender that preserves framing across `WouldBlock`:
/// if a write stalls before any byte is written, nothing touches the stream; if it
/// stalls mid-frame (`sent > 0`), the remainder is buffered and flushed before any
/// subsequent message so the peer never sees a truncated frame.
pub(super) struct SendQueue {
    active_peer_id: u64,
    frame: Vec<u8>,
    pending: Vec<u8>,
    pending_off: usize,
}

impl SendQueue {
    pub(super) fn new() -> Self {
        Self {
            active_peer_id: 0,
            frame: Vec::with_capacity(4 + 64),
            pending: Vec::new(),
            pending_off: 0,
        }
    }

    fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_off = 0;
    }

    pub(super) fn set_active_peer(&mut self, peer_id: u64) {
        self.active_peer_id = peer_id;
        self.clear_pending();
    }

    pub(super) fn clear_peer(&mut self) {
        self.set_active_peer(0);
    }

    fn flush_pending(&mut self, fd: RawFd) -> io::Result<()> {
        while self.pending_off < self.pending.len() {
            match send_raw_nonblocking(fd, &self.pending[self.pending_off..], &[]) {
                Ok(n) => self.pending_off += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                Err(e) => {
                    self.clear_pending();
                    return Err(e);
                }
            }
        }
        self.clear_pending();
        Ok(())
    }

    pub(super) fn flush_if_pending(&mut self, peer_id: u64, fd: RawFd) {
        if self.active_peer_id == peer_id && self.pending_off < self.pending.len() {
            let _ = self.flush_pending(fd);
        }
    }

    pub(super) fn send_msg(
        &mut self,
        peer_id: u64,
        fd: RawFd,
        msg: &DmabufMsg,
        fds: &[RawFd],
    ) -> io::Result<()> {
        if peer_id == 0 || self.active_peer_id != peer_id {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "dmabuf peer disconnected",
            ));
        }
        self.flush_pending(fd)?;
        self.frame.clear();
        self.frame.extend_from_slice(&[0u8; 4]);
        msg.encode_into(&mut self.frame);
        let payload_len = self.frame.len() - 4;
        if payload_len == 0 || payload_len > MAX_WIRE_PAYLOAD || fds.len() > MAX_WIRE_FDS {
            self.frame.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "dmabuf message out of bounds",
            ));
        }
        self.frame[..4].copy_from_slice(&(payload_len as u32).to_le_bytes());

        let mut sent = 0usize;
        while sent < self.frame.len() {
            let chunk_fds = if sent == 0 { fds } else { &[] };
            match send_raw_nonblocking(fd, &self.frame[sent..], chunk_fds) {
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if sent == 0 {
                        return Err(e);
                    }
                    self.pending.extend_from_slice(&self.frame[sent..]);
                    self.pending_off = 0;
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

fn recv_chunk_with_fds_into(
    fd: RawFd,
    buf: &mut [u8],
    fds: &mut VecDeque<OwnedFd>,
    max_fds: usize,
    allow_eof: bool,
) -> io::Result<Option<usize>> {
    // Reserve room for a few extra fds so unexpected excess fds are received and closed
    // cleanly instead of being truncated by the kernel.
    let cap_fds = max_fds.min(MAX_WIRE_FDS) + 4;
    // SAFETY: `CMSG_SPACE` is a pure size calculation for `cap_fds` `RawFd` entries.
    let cmsg_space =
        unsafe { libc::CMSG_SPACE((cap_fds * std::mem::size_of::<RawFd>()) as u32) as usize };
    let mut ctrl = [0u64; CMSG_CAP_WORDS];
    if cmsg_space > std::mem::size_of_val(&ctrl) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dmabuf cmsg overflow",
        ));
    }

    loop {
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        // SAFETY: `libc::msghdr` is a plain C struct where all-zeroes is a valid initial state.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_space as _;

        // SAFETY: `msg`, `iov`, `buf`, and `ctrl` remain valid for the duration of `recvmsg`.
        let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }

        // Immediately take ownership of every received fd so any error path drops and
        // closes them without leaking.
        // SAFETY: `msg.msg_control` was populated by the kernel within `ctrl`.
        let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        while !cmsg.is_null() {
            // SAFETY: `cmsg` points within the kernel-populated control buffer; each `RawFd`
            // extracted from `SCM_RIGHTS` is a newly received fd owned exclusively by us.
            unsafe {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let hdr_len = libc::CMSG_LEN(0) as usize;
                    #[expect(
                        clippy::allow_attributes,
                        reason = "cmsg_len width differs between glibc and musl"
                    )]
                    #[allow(
                        clippy::unnecessary_cast,
                        reason = "cmsg_len width differs between glibc and musl"
                    )]
                    let data_len = ((*cmsg).cmsg_len as usize).saturating_sub(hdr_len);
                    let count = data_len / std::mem::size_of::<RawFd>();
                    let data = libc::CMSG_DATA(cmsg);
                    for k in 0..count {
                        let mut raw: RawFd = -1;
                        std::ptr::copy_nonoverlapping(
                            data.add(k * std::mem::size_of::<RawFd>()),
                            (&mut raw as *mut RawFd).cast::<u8>(),
                            std::mem::size_of::<RawFd>(),
                        );
                        if raw >= 0 {
                            fds.push_back(OwnedFd::from_raw_fd(raw));
                        }
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }

        if (msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC)) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "dmabuf recvmsg truncated",
            ));
        }
        if fds.len() > max_fds {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "dmabuf recvmsg exceeded max_fds",
            ));
        }
        if n == 0 {
            return if allow_eof {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "dmabuf stream truncated",
                ))
            };
        }
        return Ok(Some(n as usize));
    }
}

/// Receives one length-framed payload and up to `max_fds` `SCM_RIGHTS` file descriptors
/// from `fd`. Returns `Ok(None)` on clean EOF.
///
/// A timeout/would-block before any bytes are read bubbles up as `WouldBlock`/`TimedOut`
/// so the listener loop can check shutdown and retry; once a frame has started (`got > 0`),
/// a mid-frame timeout returns `BrokenPipe` so the caller never discards partial frame
/// bytes and desynchronizes framing.
pub fn recv_msg_with_fds(fd: RawFd, max_fds: usize) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
    let map_mid_frame_err = |err: io::Error| match err.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
            io::Error::new(io::ErrorKind::BrokenPipe, "dmabuf mid-frame read timeout")
        }
        _ => err,
    };
    let mut fds = VecDeque::new();
    let mut len_buf = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        let chunk = recv_chunk_with_fds_into(fd, &mut len_buf[got..], &mut fds, max_fds, got == 0);
        match if got == 0 {
            chunk?
        } else {
            chunk.map_err(map_mid_frame_err)?
        } {
            None => return Ok(None),
            Some(n) => got += n,
        }
    }
    let payload_len = u32::from_le_bytes(len_buf) as usize;
    if payload_len == 0 || payload_len > MAX_WIRE_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid dmabuf message length",
        ));
    }
    let mut payload = vec![0u8; payload_len];
    let mut read = 0usize;
    while read < payload_len {
        let Some(n) = recv_chunk_with_fds_into(fd, &mut payload[read..], &mut fds, max_fds, false)
            .map_err(map_mid_frame_err)?
        else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "dmabuf payload truncated",
            ));
        };
        read += n;
    }
    Ok(Some((payload, Vec::from(fds))))
}

#[derive(Debug)]
pub(super) enum RecvFds {
    None,
    One(OwnedFd),
    Many(Vec<OwnedFd>),
}

impl RecvFds {
    pub(super) fn into_one(self) -> Option<OwnedFd> {
        match self {
            RecvFds::One(f) => Some(f),
            RecvFds::Many(mut v) => v.drain(..).next(),
            RecvFds::None => None,
        }
    }

    pub(super) fn into_vec(self) -> Vec<OwnedFd> {
        match self {
            RecvFds::None => Vec::new(),
            RecvFds::One(f) => vec![f],
            RecvFds::Many(v) => v,
        }
    }
}

/// Reusable single-syscall buffered reader for `run_listener`: reads length prefix and
/// payload in a single `recvmsg` into a pre-allocated buffer with stack `cmsg` storage,
/// eliminating per-frame heap allocations on the Linux DMA-BUF hot path.
pub(super) struct MsgReader {
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    fds: VecDeque<OwnedFd>,
}

impl MsgReader {
    pub(super) fn new() -> Self {
        Self {
            buf: vec![0u8; 4 + MAX_WIRE_PAYLOAD],
            pos: 0,
            len: 0,
            fds: VecDeque::with_capacity(MAX_WIRE_FDS),
        }
    }

    pub(super) fn reset(&mut self) {
        self.pos = 0;
        self.len = 0;
        self.fds.clear();
    }

    pub(super) fn has_buffered(&self) -> bool {
        self.pos < self.len
    }

    pub(super) fn recv_next(&mut self, fd: RawFd) -> io::Result<Option<(DmabufMsg, RecvFds)>> {
        loop {
            let avail = self.len - self.pos;
            if avail >= 4 {
                let len_bytes: [u8; 4] = [
                    self.buf[self.pos],
                    self.buf[self.pos + 1],
                    self.buf[self.pos + 2],
                    self.buf[self.pos + 3],
                ];
                let payload_len = u32::from_le_bytes(len_bytes) as usize;
                if payload_len == 0 || payload_len > MAX_WIRE_PAYLOAD || payload_len > MAX_MSG_BYTES
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid dmabuf message length",
                    ));
                }
                if avail >= 4 + payload_len {
                    let start = self.pos + 4;
                    let end = start + payload_len;
                    let msg = DmabufMsg::decode(&self.buf[start..end]).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "invalid dmabuf message")
                    })?;
                    self.pos = end;
                    if self.pos == self.len {
                        self.pos = 0;
                        self.len = 0;
                    }
                    let need = msg.expected_fds();
                    if self.fds.len() < need {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "dmabuf missing expected fds",
                        ));
                    }
                    let fds = match need {
                        0 => RecvFds::None,
                        1 => match self.fds.pop_front() {
                            Some(f) => RecvFds::One(f),
                            None => {
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    "dmabuf missing expected fd",
                                ));
                            }
                        },
                        n => {
                            let mut out = Vec::with_capacity(n);
                            for _ in 0..n {
                                if let Some(f) = self.fds.pop_front() {
                                    out.push(f);
                                }
                            }
                            RecvFds::Many(out)
                        }
                    };
                    // Linux `unix_stream_read_generic` can coalesce a 0-fd skb with a
                    // following skb that carries `SCM_RIGHTS`, so `self.fds` may hold fds
                    // for a later message still in `self.buf[self.pos..self.len]`. Once
                    // all buffered bytes are drained (`self.pos == self.len`), any leftover
                    // fds are guaranteed excess and must fail closed so they cannot shift
                    // onto future messages.
                    if self.pos == self.len && !self.fds.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "dmabuf unexpected excess fds",
                        ));
                    }
                    return Ok(Some((msg, fds)));
                }
            }
            if self.pos > 0 {
                self.buf.copy_within(self.pos..self.len, 0);
                self.len -= self.pos;
                self.pos = 0;
            }
            let at_boundary = self.len == 0;
            let res = recv_chunk_with_fds_into(
                fd,
                &mut self.buf[self.len..],
                &mut self.fds,
                MAX_WIRE_FDS,
                at_boundary,
            );
            match res {
                Ok(None) => return Ok(None),
                Ok(Some(n)) => self.len += n,
                Err(e)
                    if !at_boundary
                        && matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "dmabuf mid-frame read timeout",
                    ));
                }
                Err(e) => return Err(e),
            }
        }
    }
}
