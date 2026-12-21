//! Linux host zero-copy DMA-BUF frame receiver over a Unix domain socket (`SCM_RIGHTS`).
//!
//! Receives `DmabufSurface` (DMA-BUF file descriptors) and `DmabufFrame` (optional sync
//! fence fd) messages from PeerParty's native Linux Vulkan capture layer, tracks the
//! active surface and latest frame for `vkblit`, and toggles `FLAG_DMABUF_ACTIVE` on the
//! slot's `RingBlock` only once the compositor has actually imported the DMA-BUF surface.

#[cfg(unix)]
mod imp {
    use std::collections::VecDeque;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use peerparty_base::sync::Mutex;
    use peerparty_protocol::frame_ring::FLAG_DMABUF_ACTIVE;
    #[cfg(test)]
    use peerparty_protocol::frame_ring::SLOTS;
    pub use peerparty_vk_proto::dmabuf::DmabufHostCaps;
    use peerparty_vk_proto::dmabuf::{
        DmabufFrame, DmabufMsg, DmabufRelease, DmabufSurface, DmabufSurfaceReject, MAX_MSG_BYTES,
    };

    use crate::ring::RingBlock;

    const MAX_WIRE_PAYLOAD: usize = 4096;
    const MAX_WIRE_FDS: usize = 16;
    /// 256 bytes of 8-byte-aligned stack storage for `SCM_RIGHTS` control messages
    /// (accommodates `MAX_WIRE_FDS + 4` file descriptors without heap allocation).
    const CMSG_CAP_WORDS: usize = 32;

    fn token() -> String {
        peerparty_base::random_array::<8>()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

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
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = iovs.as_mut_ptr();
            msg.msg_iovlen = iovlen;

            if sent == 0 && !fds.is_empty() {
                msg.msg_control = ctrl.as_mut_ptr().cast();
                msg.msg_controllen = cmsg_space as _;
                let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
                if cmsg.is_null() {
                    return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
                }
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
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;

        let mut ctrl = [0u64; CMSG_CAP_WORDS];
        if !fds.is_empty() {
            let fds_bytes = std::mem::size_of_val(fds);
            let cmsg_space = unsafe { libc::CMSG_SPACE(fds_bytes as u32) as usize };
            if cmsg_space > std::mem::size_of_val(&ctrl) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "dmabuf cmsg overflow",
                ));
            }
            msg.msg_control = ctrl.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_space as _;
            let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
            if cmsg.is_null() {
                return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
            }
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
    struct SendQueue {
        active_peer_id: u64,
        frame: Vec<u8>,
        pending: Vec<u8>,
        pending_off: usize,
    }

    impl SendQueue {
        fn new() -> Self {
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

        fn set_active_peer(&mut self, peer_id: u64) {
            self.active_peer_id = peer_id;
            self.clear_pending();
        }

        fn clear_peer(&mut self) {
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

        fn flush_if_pending(&mut self, peer_id: u64, fd: RawFd) {
            if self.active_peer_id == peer_id && self.pending_off < self.pending.len() {
                let _ = self.flush_pending(fd);
            }
        }

        fn send_msg(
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
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = ctrl.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_space as _;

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
    pub fn recv_msg_with_fds(
        fd: RawFd,
        max_fds: usize,
    ) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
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
            let chunk =
                recv_chunk_with_fds_into(fd, &mut len_buf[got..], &mut fds, max_fds, got == 0);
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
            let Some(n) =
                recv_chunk_with_fds_into(fd, &mut payload[read..], &mut fds, max_fds, false)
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
    enum RecvFds {
        None,
        One(OwnedFd),
        Many(Vec<OwnedFd>),
    }

    impl RecvFds {
        fn into_one(self) -> Option<OwnedFd> {
            match self {
                RecvFds::One(f) => Some(f),
                RecvFds::Many(mut v) => v.drain(..).next(),
                RecvFds::None => None,
            }
        }

        fn into_vec(self) -> Vec<OwnedFd> {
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
    struct MsgReader {
        buf: Vec<u8>,
        pos: usize,
        len: usize,
        fds: VecDeque<OwnedFd>,
    }

    impl MsgReader {
        fn new() -> Self {
            Self {
                buf: vec![0u8; 4 + MAX_WIRE_PAYLOAD],
                pos: 0,
                len: 0,
                fds: VecDeque::with_capacity(MAX_WIRE_FDS),
            }
        }

        fn reset(&mut self) {
            self.pos = 0;
            self.len = 0;
            self.fds.clear();
        }

        fn has_buffered(&self) -> bool {
            self.pos < self.len
        }

        fn recv_next(&mut self, fd: RawFd) -> io::Result<Option<(DmabufMsg, RecvFds)>> {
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
                    if payload_len == 0
                        || payload_len > MAX_WIRE_PAYLOAD
                        || payload_len > MAX_MSG_BYTES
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

    /// One generation of DMA-BUF capture images announced by the Vulkan capture layer.
    pub struct DmabufSurfaceSet {
        pub surface: DmabufSurface,
        pub fds: Vec<OwnedFd>,
        /// Host-side monotonic epoch assigned on every `DmabufMsg::Surface` so a
        /// reconnected peer or recreated `VkDevice` reusing `generation == 1` is never
        /// mistaken for the previous surface set.
        pub surface_epoch: u64,
        /// Connection ID of the peer that announced this surface set, used to fence
        /// `Release`, `SurfaceReject`, and `FLAG_DMABUF_ACTIVE` ref-counting.
        pub peer_id: u64,
    }

    type WakeFn = Arc<dyn Fn() + Send + Sync>;

    #[derive(Clone)]
    struct PeerHandle {
        id: u64,
        stream: Arc<UnixStream>,
    }

    impl PeerHandle {
        fn as_raw_fd(&self) -> RawFd {
            self.stream.as_raw_fd()
        }
    }

    struct ReceiverInner {
        slot: u32,
        shutdown: AtomicBool,
        active: AtomicBool,
        imported: AtomicBool,
        active_peer_id: AtomicU64,
        next_surface_epoch: AtomicU64,
        import_refs: Mutex<(u64, usize)>,
        latest_seq: AtomicU64,
        surface: Mutex<Option<Arc<DmabufSurfaceSet>>>,
        latest_frame: Mutex<Option<(u64, DmabufFrame, Option<OwnedFd>)>>,
        ring: Mutex<Option<Arc<RingBlock>>>,
        peer: Mutex<Option<PeerHandle>>,
        send_buf: Mutex<SendQueue>,
        host_caps: Mutex<Option<DmabufHostCaps>>,
        wake: Mutex<Option<WakeFn>>,
    }

    impl ReceiverInner {
        fn send_msg_on_peer(&self, peer: &PeerHandle, msg: &DmabufMsg, fds: &[RawFd]) {
            let _ = self
                .send_buf
                .lock()
                .send_msg(peer.id, peer.as_raw_fd(), msg, fds);
        }

        fn fire_wake(&self) {
            let cb = self.wake.lock().clone();
            if let Some(f) = cb {
                f();
            }
        }

        fn clear_on_disconnect(&self) {
            self.active_peer_id.store(0, Ordering::Release);
            *self.peer.lock() = None;
            self.send_buf.lock().clear_peer();
            self.active.store(false, Ordering::Release);
            *self.import_refs.lock() = (0, 0);
            self.imported.store(false, Ordering::Release);
            *self.surface.lock() = None;
            *self.latest_frame.lock() = None;
            if let Some(ring) = self.ring.lock().as_ref()
                && ring.header().set_flag(FLAG_DMABUF_ACTIVE, false)
            {
                ring.signal_pace();
            }
            self.fire_wake();
        }
    }

    /// Background Unix domain socket listener receiving zero-copy DMA-BUF surfaces and
    /// frames for one game slot.
    pub struct DmabufReceiver {
        sock_path: String,
        inner: Arc<ReceiverInner>,
        thread: Option<JoinHandle<()>>,
    }

    fn send_release_on(inner: &ReceiverInner, peer: &PeerHandle, generation: u32, slot: u8) {
        inner.send_msg_on_peer(
            peer,
            &DmabufMsg::Release(DmabufRelease { generation, slot }),
            &[],
        );
    }

    fn send_latest_host_caps_on(inner: &ReceiverInner, peer: &PeerHandle) {
        // Hold `send_buf` across the `host_caps` snapshot and wire write so a concurrent
        // `Hello` and `set_host_caps` can never serialize older capabilities after newer ones.
        let mut queue = inner.send_buf.lock();
        let Some(caps) = inner.host_caps.lock().clone() else {
            return;
        };
        let _ = queue.send_msg(peer.id, peer.as_raw_fd(), &DmabufMsg::HostCaps(caps), &[]);
    }

    fn send_surface_reject_on(
        inner: &ReceiverInner,
        peer: &PeerHandle,
        generation: u32,
        force_linear: bool,
    ) {
        inner.send_msg_on_peer(
            peer,
            &DmabufMsg::SurfaceReject(DmabufSurfaceReject {
                generation,
                force_linear,
            }),
            &[],
        );
    }

    fn send_latest_pace_ring_on(inner: &ReceiverInner, peer: &PeerHandle) {
        // Hold `send_buf` across the `ring` snapshot and wire write so a concurrent `Hello`
        // and `bind_ring` can never serialize an older ring fd after a newer one.
        let mut queue = inner.send_buf.lock();
        let Some(ring) = inner.ring.lock().clone() else {
            return;
        };
        let Some(fd) = ring.file_raw_fd() else { return };
        let _ = queue.send_msg(peer.id, peer.as_raw_fd(), &DmabufMsg::PaceRing, &[fd]);
    }

    impl DmabufReceiver {
        /// Binds a `0600` Unix domain socket in `dir` for `(pid, slot)` and spawns its
        /// background receiver thread.
        pub fn create(dir: &Path, pid: u32, slot: u32) -> Option<Arc<DmabufReceiver>> {
            let path = dir.join(format!("peerparty-dmabuf-{pid}-{slot}-{}.sock", token()));
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path).ok()?;
            if std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).is_err() {
                drop(listener);
                let _ = std::fs::remove_file(&path);
                return None;
            }
            if listener.set_nonblocking(true).is_err() {
                drop(listener);
                let _ = std::fs::remove_file(&path);
                return None;
            }
            let sock_path = path.to_string_lossy().into_owned();
            let inner = Arc::new(ReceiverInner {
                slot,
                shutdown: AtomicBool::new(false),
                active: AtomicBool::new(false),
                imported: AtomicBool::new(false),
                active_peer_id: AtomicU64::new(0),
                next_surface_epoch: AtomicU64::new(0),
                import_refs: Mutex::new((0, 0)),
                latest_seq: AtomicU64::new(0),
                surface: Mutex::new(None),
                latest_frame: Mutex::new(None),
                ring: Mutex::new(None),
                peer: Mutex::new(None),
                send_buf: Mutex::new(SendQueue::new()),
                host_caps: Mutex::new(None),
                wake: Mutex::new(None),
            });
            let bg = inner.clone();
            let thread = match std::thread::Builder::new()
                .name(format!("peerparty-dmabuf-{slot}"))
                .spawn(move || run_listener(listener, bg))
            {
                Ok(t) => t,
                Err(_) => {
                    let _ = std::fs::remove_file(&path);
                    return None;
                }
            };
            Some(Arc::new(DmabufReceiver {
                sock_path,
                inner,
                thread: Some(thread),
            }))
        }

        pub fn sock_path(&self) -> &str {
            &self.sock_path
        }

        /// Binds or detaches the slot's `RingBlock` so `set_imported` and disconnects
        /// keep `FLAG_DMABUF_ACTIVE` in sync with compositor import state.
        pub fn bind_ring(&self, ring: Option<Arc<RingBlock>>) {
            let mut guard = self.inner.ring.lock();
            let same = match (guard.as_ref(), ring.as_ref()) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if same {
                return;
            }
            if let Some(old) = guard.take()
                && old.header().set_flag(FLAG_DMABUF_ACTIVE, false)
            {
                old.signal_pace();
            }
            if let Some(new_ring) = &ring {
                let imported = self.inner.imported.load(Ordering::Acquire);
                new_ring.header().set_flag(FLAG_DMABUF_ACTIVE, imported);
            }
            let has_ring = ring.is_some();
            *guard = ring;
            drop(guard);
            if has_ring && let Some(peer) = self.inner.peer.lock().clone() {
                send_latest_pace_ring_on(&self.inner, &peer);
            }
        }

        /// Updates whether `vkblit` has actively imported the current DMA-BUF surface and
        /// reflects that state into `FLAG_DMABUF_ACTIVE` on the bound `RingBlock`.
        pub fn set_imported(&self, imported: bool) {
            let mut refs = self.inner.import_refs.lock();
            if imported {
                let peer_id = self.inner.active_peer_id.load(Ordering::Acquire);
                *refs = (peer_id, 1);
            } else {
                *refs = (0, 0);
            }
            self.inner.imported.store(imported, Ordering::Release);
            if let Some(ring) = self.inner.ring.lock().as_ref() {
                let was = ring.header().set_flag(FLAG_DMABUF_ACTIVE, imported);
                if was && !imported {
                    ring.signal_pace();
                }
            }
        }

        /// Records one active compositor import for `peer_id` and sets `FLAG_DMABUF_ACTIVE`
        /// when `peer_id` is still the connected peer. Ref-counted per peer so multi-monitor
        /// migration cannot have an outgoing monitor's `forget()` clobber the incoming
        /// monitor's active import.
        pub fn acquire_import(&self, peer_id: u64) {
            if peer_id == 0 {
                return;
            }
            let mut refs = self.inner.import_refs.lock();
            if self.inner.active_peer_id.load(Ordering::Acquire) != peer_id {
                return;
            }
            if refs.0 != peer_id {
                *refs = (peer_id, 1);
            } else {
                refs.1 = refs.1.saturating_add(1);
            }
            self.inner.imported.store(true, Ordering::Release);
            if let Some(ring) = self.inner.ring.lock().as_ref() {
                ring.header().set_flag(FLAG_DMABUF_ACTIVE, true);
            }
        }

        /// Releases one compositor import reference for `peer_id`, clearing
        /// `FLAG_DMABUF_ACTIVE` only when no compositor still holds an import for that peer.
        pub fn release_import(&self, peer_id: u64) {
            if peer_id == 0 {
                return;
            }
            let mut refs = self.inner.import_refs.lock();
            if refs.0 != peer_id || refs.1 == 0 {
                return;
            }
            refs.1 -= 1;
            if refs.1 == 0 {
                refs.0 = 0;
                self.inner.imported.store(false, Ordering::Release);
                if let Some(ring) = self.inner.ring.lock().as_ref()
                    && ring.header().set_flag(FLAG_DMABUF_ACTIVE, false)
                {
                    ring.signal_pace();
                }
            }
        }

        /// Returns whether `vkblit` currently has this receiver's DMA-BUF surface imported.
        pub fn is_imported(&self) -> bool {
            self.inner.imported.load(Ordering::Acquire)
        }

        /// Registers or clears a callback invoked when a new DMA-BUF surface or frame
        /// arrives so the compositor wakes immediately without polling delay.
        pub fn set_wake(&self, wake: Option<WakeFn>) {
            *self.inner.wake.lock() = wake;
        }

        /// Returns the latest announced DMA-BUF surface set, if any.
        pub fn surface(&self) -> Option<Arc<DmabufSurfaceSet>> {
            self.inner.surface.lock().clone()
        }

        /// Takes the latest unconsumed `(DmabufFrame, Option<OwnedFd>)`, if any.
        pub fn take_frame(&self) -> Option<(DmabufFrame, Option<OwnedFd>)> {
            self.inner
                .latest_frame
                .lock()
                .take()
                .map(|(_, frame, sync_fd)| (frame, sync_fd))
        }

        /// Takes the latest unconsumed `(DmabufFrame, Option<OwnedFd>)` only when it belongs
        /// to `surface_epoch`, leaving frames from a newer surface epoch intact for the
        /// compositor's next import pass.
        pub fn take_frame_for_epoch(
            &self,
            surface_epoch: u64,
        ) -> Option<(DmabufFrame, Option<OwnedFd>)> {
            let mut guard = self.inner.latest_frame.lock();
            if guard
                .as_ref()
                .is_some_and(|(ep, _, _)| *ep == surface_epoch)
            {
                guard.take().map(|(_, frame, sync_fd)| (frame, sync_fd))
            } else {
                None
            }
        }

        /// Monotonic counter incremented on every incoming `DmabufFrame` for fast dirty checks.
        pub fn latest_seq(&self) -> u64 {
            self.inner.latest_seq.load(Ordering::Acquire)
        }

        /// Best-effort non-blocking write of `DmabufMsg::Release` to the active peer stream.
        pub fn send_release(&self, generation: u32, slot: u8) {
            let Some(peer) = self.inner.peer.lock().clone() else {
                return;
            };
            send_release_on(&self.inner, &peer, generation, slot);
        }

        /// Best-effort non-blocking write of `DmabufMsg::Release` fenced to `peer_id` so a
        /// deferred release from a disconnected peer can never be delivered to a newer peer
        /// that reused `generation`.
        pub fn send_release_for_peer(&self, peer_id: u64, generation: u32, slot: u8) {
            let Some(peer) = self.inner.peer.lock().clone() else {
                return;
            };
            if peer.id != peer_id {
                return;
            }
            send_release_on(&self.inner, &peer, generation, slot);
        }

        /// Stores the compositor GPU's importable DRM modifier capabilities so they are
        /// sent immediately after `Hello` (and pushes them right away if a peer is already
        /// connected).
        pub fn set_host_caps(&self, caps: Option<DmabufHostCaps>) {
            let mut guard = self.inner.host_caps.lock();
            if *guard == caps {
                return;
            }
            let has_caps = caps.is_some();
            *guard = caps;
            drop(guard);
            if has_caps && let Some(peer) = self.inner.peer.lock().clone() {
                send_latest_host_caps_on(&self.inner, &peer);
            }
        }

        /// Best-effort non-blocking write of `DmabufMsg::SurfaceReject` to ask the layer
        /// to recreate a rejected non-linear surface with `DRM_FORMAT_MOD_LINEAR`.
        pub fn send_surface_reject(&self, generation: u32, force_linear: bool) {
            let Some(peer) = self.inner.peer.lock().clone() else {
                return;
            };
            send_surface_reject_on(&self.inner, &peer, generation, force_linear);
        }

        /// Best-effort non-blocking write of `DmabufMsg::SurfaceReject` fenced to `peer_id`.
        pub fn send_surface_reject_for_peer(
            &self,
            peer_id: u64,
            generation: u32,
            force_linear: bool,
        ) {
            let Some(peer) = self.inner.peer.lock().clone() else {
                return;
            };
            if peer.id != peer_id {
                return;
            }
            send_surface_reject_on(&self.inner, &peer, generation, force_linear);
        }
    }

    impl Drop for DmabufReceiver {
        fn drop(&mut self) {
            self.inner.shutdown.store(true, Ordering::Release);
            let _ = UnixStream::connect(&self.sock_path);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            let _ = std::fs::remove_file(&self.sock_path);
            if let Some(ring) = self.inner.ring.lock().as_ref()
                && ring.header().set_flag(FLAG_DMABUF_ACTIVE, false)
            {
                ring.signal_pace();
            }
        }
    }

    fn poll_readable(fd: RawFd, timeout_ms: i32) -> i32 {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return -1;
            }
            if rc == 0 {
                return 0;
            }
            if (pfd.revents & libc::POLLIN) != 0 {
                return 1;
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                return -1;
            }
            return 0;
        }
    }

    fn run_listener(listener: UnixListener, inner: Arc<ReceiverInner>) {
        let mut logged_hello = false;
        let mut next_peer_id: u64 = 0;
        let mut reader = MsgReader::new();
        while !inner.shutdown.load(Ordering::Acquire) {
            let rc = poll_readable(listener.as_raw_fd(), 50);
            if rc <= 0 {
                continue;
            }
            let stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::Interrupted =>
                {
                    continue;
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            };
            if inner.shutdown.load(Ordering::Acquire) {
                break;
            }
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            next_peer_id = next_peer_id.wrapping_add(1).max(1);
            let peer = PeerHandle {
                id: next_peer_id,
                stream: Arc::new(stream),
            };
            inner.send_buf.lock().set_active_peer(peer.id);
            inner.active_peer_id.store(peer.id, Ordering::Release);
            *inner.peer.lock() = Some(peer.clone());
            reader.reset();
            let mut current_surface_epoch: u64 = 0;

            while !inner.shutdown.load(Ordering::Acquire) {
                inner
                    .send_buf
                    .lock()
                    .flush_if_pending(peer.id, peer.as_raw_fd());
                if !reader.has_buffered() {
                    let ready = poll_readable(peer.as_raw_fd(), 50);
                    if ready == 0 {
                        continue;
                    }
                    if ready < 0 {
                        break;
                    }
                }
                match reader.recv_next(peer.as_raw_fd()) {
                    Ok(None) => break,
                    Ok(Some((msg, fds))) => match msg {
                        DmabufMsg::Hello(h) => {
                            if !logged_hello {
                                logged_hello = true;
                                eprintln!(
                                    "peerparty: dmabuf: slot {} connected (pid {}, slot {})",
                                    inner.slot, h.pid, h.slot
                                );
                            }
                            send_latest_host_caps_on(&inner, &peer);
                            send_latest_pace_ring_on(&inner, &peer);
                        }
                        DmabufMsg::Surface(s) => {
                            if let Some((_, old_frame, _)) = inner.latest_frame.lock().take() {
                                send_release_on(
                                    &inner,
                                    &peer,
                                    old_frame.generation,
                                    old_frame.slot,
                                );
                            }
                            let surface_epoch = inner
                                .next_surface_epoch
                                .fetch_add(1, Ordering::AcqRel)
                                .wrapping_add(1)
                                .max(1);
                            current_surface_epoch = surface_epoch;
                            *inner.surface.lock() = Some(Arc::new(DmabufSurfaceSet {
                                surface: s,
                                fds: fds.into_vec(),
                                surface_epoch,
                                peer_id: peer.id,
                            }));
                            inner.active.store(true, Ordering::Release);
                            inner.fire_wake();
                        }
                        DmabufMsg::Frame(f) => {
                            let sync_fd = fds.into_one();
                            if let Some((_, old_frame, _)) = inner.latest_frame.lock().replace((
                                current_surface_epoch,
                                f,
                                sync_fd,
                            )) && (old_frame.generation != f.generation
                                || old_frame.slot != f.slot)
                            {
                                send_release_on(
                                    &inner,
                                    &peer,
                                    old_frame.generation,
                                    old_frame.slot,
                                );
                            }
                            inner.latest_seq.fetch_add(1, Ordering::AcqRel);
                            inner.fire_wake();
                        }
                        DmabufMsg::Release(_)
                        | DmabufMsg::HostCaps(_)
                        | DmabufMsg::SurfaceReject(_)
                        | DmabufMsg::PaceRing => {}
                    },
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            reader.reset();
            inner.clear_on_disconnect();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use peerparty_protocol::frame_ring::COLOR_SPACE_SRGB;
        use peerparty_vk_proto::dmabuf::{
            DRM_FORMAT_MOD_LINEAR, DmabufHello, DmabufPlane, MAX_PLANES,
        };
        use std::time::Instant;

        fn make_pipe_fd() -> OwnedFd {
            let mut fds = [-1i32; 2];
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            unsafe {
                let _ = OwnedFd::from_raw_fd(fds[1]);
                OwnedFd::from_raw_fd(fds[0])
            }
        }

        fn sample_surface() -> DmabufSurface {
            let mut planes = [DmabufPlane::default(); MAX_PLANES];
            planes[0] = DmabufPlane {
                offset: 0,
                stride: 1280 * 4,
            };
            DmabufSurface {
                generation: 1,
                width: 1280,
                height: 720,
                vk_format: 44,
                dxgi_format: 87,
                color_space: COLOR_SPACE_SRGB,
                drm_modifier: DRM_FORMAT_MOD_LINEAR,
                plane_count: 1,
                slot_count: SLOTS as u8,
                planes,
                y_flip: false,
            }
        }

        #[test]
        fn scm_rights_round_trips_surface_and_frame() {
            let (a, b) = UnixStream::pair().expect("socketpair");

            let surface = DmabufMsg::Surface(sample_surface());
            let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(a.as_raw_fd(), &surface.encode(), &raw_fds).expect("send surface");

            let (payload, rx_fds) = recv_msg_with_fds(b.as_raw_fd(), SLOTS)
                .expect("recv surface")
                .expect("some surface");
            assert_eq!(DmabufMsg::decode(&payload), Some(surface));
            assert_eq!(rx_fds.len(), SLOTS);

            let frame = DmabufMsg::Frame(DmabufFrame {
                generation: 1,
                slot: 2,
                has_sync_fd: true,
                seq: 42,
            });
            let sync = make_pipe_fd();
            send_msg_with_fds(a.as_raw_fd(), &frame.encode(), &[sync.as_raw_fd()])
                .expect("send frame");

            let (payload, rx_sync) = recv_msg_with_fds(b.as_raw_fd(), SLOTS)
                .expect("recv frame")
                .expect("some frame");
            assert_eq!(DmabufMsg::decode(&payload), Some(frame));
            assert_eq!(rx_sync.len(), 1);
        }

        #[test]
        fn receiver_handles_surface_frame_and_ring_flag() {
            let dir =
                std::env::temp_dir().join(format!("peerparty-dmabuf-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let ring = RingBlock::create_file(&dir, 777).expect("ring");
            let rx = DmabufReceiver::create(&dir, 777, 0).expect("receiver");
            rx.bind_ring(Some(ring.clone()));
            assert_eq!(
                ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
                0
            );

            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 777, slot: 0 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            let surf = sample_surface();
            let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(
                client.as_raw_fd(),
                &DmabufMsg::Surface(surf).encode(),
                &raw_fds,
            )
            .expect("send surface");

            let sync = make_pipe_fd();
            let frame = DmabufFrame {
                generation: 1,
                slot: 1,
                has_sync_fd: true,
                seq: 7,
            };
            send_msg_with_fds(
                client.as_raw_fd(),
                &DmabufMsg::Frame(frame).encode(),
                &[sync.as_raw_fd()],
            )
            .expect("send frame");

            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.latest_seq() == 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(rx.latest_seq(), 1);
            let got_surf = rx.surface().expect("surface stored");
            assert_eq!(got_surf.surface, surf);
            assert_eq!(got_surf.fds.len(), SLOTS);

            let (got_frame, got_sync) = rx.take_frame().expect("frame stored");
            assert_eq!(got_frame, frame);
            assert!(got_sync.is_some());

            // FLAG_DMABUF_ACTIVE stays clear until vkblit confirms import.
            assert_eq!(
                ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
                0
            );
            rx.set_imported(true);
            assert_ne!(
                ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
                0
            );

            // Host -> layer PaceRing fd arrives on Hello when a RingBlock is bound.
            let (pace_bytes, pace_fds) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv pace ring")
                .expect("some pace ring");
            assert_eq!(DmabufMsg::decode(&pace_bytes), Some(DmabufMsg::PaceRing));
            assert_eq!(pace_fds.len(), 1);

            // Host -> layer release message arrives cleanly.
            rx.send_release(1, 1);
            let (rel_bytes, rel_fds) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv release")
                .expect("some release");
            assert_eq!(
                DmabufMsg::decode(&rel_bytes),
                Some(DmabufMsg::Release(DmabufRelease {
                    generation: 1,
                    slot: 1
                }))
            );
            assert!(rel_fds.is_empty());

            // Disconnect clears FLAG_DMABUF_ACTIVE and surface state.
            drop(client);
            let deadline = Instant::now() + Duration::from_secs(2);
            while (ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE) != 0
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
                0
            );
            assert!(rx.surface().is_none());

            let sock_path = rx.sock_path().to_string();
            drop(rx);
            assert!(!Path::new(&sock_path).exists(), "socket removed on drop");
            drop(ring);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn listener_releases_overwritten_and_surface_replaced_frames() {
            let dir = std::env::temp_dir()
                .join(format!("peerparty-dmabuf-rel-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let rx = DmabufReceiver::create(&dir, 778, 0).expect("receiver");

            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 778, slot: 0 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            let surf1 = sample_surface();
            let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(
                client.as_raw_fd(),
                &DmabufMsg::Surface(surf1).encode(),
                &raw_fds,
            )
            .expect("send surface 1");

            // Frame 0 on slot 0 is overwritten by Frame 1 on slot 1 before take_frame().
            let f0 = DmabufFrame {
                generation: 1,
                slot: 0,
                has_sync_fd: false,
                seq: 1,
            };
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Frame(f0).encode(), &[])
                .expect("send f0");
            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.latest_seq() < 1 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(rx.latest_seq(), 1);

            let f1 = DmabufFrame {
                generation: 1,
                slot: 1,
                has_sync_fd: false,
                seq: 2,
            };
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Frame(f1).encode(), &[])
                .expect("send f1");
            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.latest_seq() < 2 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(rx.latest_seq(), 2);

            let (rel_bytes, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv release for overwritten frame")
                .expect("some release");
            assert_eq!(
                DmabufMsg::decode(&rel_bytes),
                Some(DmabufMsg::Release(DmabufRelease {
                    generation: 1,
                    slot: 0
                }))
            );

            // Replacing active surface while f1 (slot 1) is unconsumed must also release slot 1.
            let mut surf2 = sample_surface();
            surf2.generation = 2;
            let pipes2 = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds2: Vec<RawFd> = pipes2.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(
                client.as_raw_fd(),
                &DmabufMsg::Surface(surf2).encode(),
                &raw_fds2,
            )
            .expect("send surface 2");

            let (rel_bytes2, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv release for surface-replaced frame")
                .expect("some release");
            assert_eq!(
                DmabufMsg::decode(&rel_bytes2),
                Some(DmabufMsg::Release(DmabufRelease {
                    generation: 1,
                    slot: 1
                }))
            );
            assert!(rx.take_frame().is_none());

            drop(client);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn listener_sends_host_caps_on_hello_and_forwards_surface_reject() {
            let dir = std::env::temp_dir()
                .join(format!("peerparty-dmabuf-caps-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let rx = DmabufReceiver::create(&dir, 779, 0).expect("receiver");
            let caps = DmabufHostCaps {
                device_uuid: [0x42; 16],
                driver_uuid: [0x24; 16],
                supports_modifiers: true,
                formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
                    vk_format: 44,
                    modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
                }],
            };
            rx.set_host_caps(Some(caps.clone()));

            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 779, slot: 0 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            let (caps_bytes, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv host caps")
                .expect("some host caps");
            assert_eq!(
                DmabufMsg::decode(&caps_bytes),
                Some(DmabufMsg::HostCaps(caps))
            );

            rx.send_surface_reject(5, true);
            let (rej_bytes, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv surface reject")
                .expect("some reject");
            assert_eq!(
                DmabufMsg::decode(&rej_bytes),
                Some(DmabufMsg::SurfaceReject(DmabufSurfaceReject {
                    generation: 5,
                    force_linear: true
                }))
            );

            drop(client);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn recv_msg_with_fds_fails_closed_on_mid_frame_timeout() {
            use std::io::Write;

            let (mut writer, reader) = UnixStream::pair().expect("socketpair");
            reader
                .set_read_timeout(Some(Duration::from_millis(20)))
                .expect("timeout");

            // Write a 4-byte length prefix claiming 16 bytes, plus only 2 payload bytes.
            writer.write_all(&16u32.to_le_bytes()).expect("write len");
            writer
                .write_all(&[0xaa, 0xbb])
                .expect("write partial payload");

            let err =
                recv_msg_with_fds(reader.as_raw_fd(), 1).expect_err("mid-frame timeout must fail");
            assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        }

        #[test]
        fn concurrent_host_sends_preserve_message_framing() {
            let dir = std::env::temp_dir()
                .join(format!("peerparty-dmabuf-conc-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let rx = DmabufReceiver::create(&dir, 780, 0).expect("receiver");

            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 780, slot: 0 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            // Wait until the listener has accepted and stored the peer stream.
            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.inner.peer.lock().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(rx.inner.peer.lock().is_some());

            let rx1 = rx.clone();
            let rx2 = rx.clone();
            let t1 = std::thread::spawn(move || {
                for g in 1..=50u32 {
                    rx1.send_release(g, (g % 3) as u8);
                }
            });
            let t2 = std::thread::spawn(move || {
                for g in 101..=150u32 {
                    rx2.send_surface_reject(g, true);
                }
            });
            t1.join().unwrap();
            t2.join().unwrap();

            let mut releases = 0usize;
            let mut rejects = 0usize;
            for _ in 0..100 {
                let (bytes, fds) = recv_msg_with_fds(client.as_raw_fd(), 1)
                    .expect("recv concurrent msg")
                    .expect("some msg");
                assert!(fds.is_empty());
                match DmabufMsg::decode(&bytes) {
                    Some(DmabufMsg::Release(_)) => releases += 1,
                    Some(DmabufMsg::SurfaceReject(_)) => rejects += 1,
                    other => panic!("unexpected or corrupt message: {other:?}"),
                }
            }
            assert_eq!((releases, rejects), (50, 50));

            drop(client);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn msg_reader_handles_coalesced_frames_with_and_without_fds_and_mid_frame_timeout() {
            use std::io::Write;

            let (mut a, b) = UnixStream::pair().expect("socketpair");
            b.set_read_timeout(Some(Duration::from_millis(20)))
                .expect("timeout");
            let mut reader = MsgReader::new();

            // Send three back-to-back messages before reading: Frame with sync_fd, Frame
            // without sync_fd, and Surface with 3 fds.
            let f1 = DmabufFrame {
                generation: 1,
                slot: 0,
                has_sync_fd: true,
                seq: 10,
            };
            let sync = make_pipe_fd();
            send_msg_with_fds(
                a.as_raw_fd(),
                &DmabufMsg::Frame(f1).encode(),
                &[sync.as_raw_fd()],
            )
            .expect("send f1");

            let f2 = DmabufFrame {
                generation: 1,
                slot: 1,
                has_sync_fd: false,
                seq: 11,
            };
            send_msg_with_fds(a.as_raw_fd(), &DmabufMsg::Frame(f2).encode(), &[]).expect("send f2");

            let surf = sample_surface();
            let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(a.as_raw_fd(), &DmabufMsg::Surface(surf).encode(), &raw_fds)
                .expect("send surface");

            let (m1, fds1) = reader
                .recv_next(b.as_raw_fd())
                .expect("recv f1")
                .expect("some f1");
            assert_eq!(m1, DmabufMsg::Frame(f1));
            assert!(fds1.into_one().is_some());

            let (m2, fds2) = reader
                .recv_next(b.as_raw_fd())
                .expect("recv f2")
                .expect("some f2");
            assert_eq!(m2, DmabufMsg::Frame(f2));
            assert!(fds2.into_one().is_none());

            let (m3, fds3) = reader
                .recv_next(b.as_raw_fd())
                .expect("recv surf")
                .expect("some surf");
            assert_eq!(m3, DmabufMsg::Surface(surf));
            assert_eq!(fds3.into_vec().len(), SLOTS);

            // Clean boundary timeout returns WouldBlock/TimedOut; mid-frame timeout returns BrokenPipe.
            let idle_err = reader.recv_next(b.as_raw_fd()).expect_err("idle timeout");
            assert!(matches!(
                idle_err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ));

            a.write_all(&20u32.to_le_bytes()).expect("partial len");
            a.write_all(&[1, 2, 3]).expect("partial payload");
            let mid_err = reader
                .recv_next(b.as_raw_fd())
                .expect_err("mid-frame timeout must fail closed");
            assert_eq!(mid_err.kind(), io::ErrorKind::BrokenPipe);
        }

        #[test]
        fn msg_reader_rejects_excess_fds_instead_of_shifting() {
            let (a, b) = UnixStream::pair().expect("socketpair");
            b.set_read_timeout(Some(Duration::from_millis(50)))
                .expect("timeout");
            let mut reader = MsgReader::new();

            // Send a 0-fd Frame message with an unexpected attached fd.
            let bad = DmabufFrame {
                generation: 1,
                slot: 0,
                has_sync_fd: false,
                seq: 1,
            };
            let stray = make_pipe_fd();
            send_msg_with_fds(
                a.as_raw_fd(),
                &DmabufMsg::Frame(bad).encode(),
                &[stray.as_raw_fd()],
            )
            .expect("send bad frame");

            let err = reader
                .recv_next(b.as_raw_fd())
                .expect_err("excess fd must fail closed");
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }

        #[test]
        fn early_connect_receives_prepopulated_and_updated_host_caps() {
            let dir = std::env::temp_dir().join(format!(
                "peerparty-dmabuf-early-caps-test-{}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            let rx = DmabufReceiver::create(&dir, 781, 0).expect("receiver");
            let initial_caps = DmabufHostCaps {
                device_uuid: [0x11; 16],
                driver_uuid: [0x22; 16],
                supports_modifiers: true,
                formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
                    vk_format: 44,
                    modifiers: vec![0x0100_0000_0000_0004, DRM_FORMAT_MOD_LINEAR],
                }],
            };
            // Pre-populate host caps before any client connects (simulating pre-spawn probe).
            rx.set_host_caps(Some(initial_caps.clone()));

            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 781, slot: 0 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            let (caps_bytes, caps_fds) = recv_msg_with_fds(client.as_raw_fd(), 4)
                .expect("recv initial host caps")
                .expect("initial host caps msg");
            assert!(caps_fds.is_empty());
            assert_eq!(
                DmabufMsg::decode(&caps_bytes),
                Some(DmabufMsg::HostCaps(initial_caps.clone()))
            );

            // Setting identical caps again must be a no-op (no duplicate sent).
            rx.set_host_caps(Some(initial_caps));

            // Updating to authoritative compositor caps pushes immediately to the connected peer.
            let updated_caps = DmabufHostCaps {
                device_uuid: [0x33; 16],
                driver_uuid: [0x44; 16],
                supports_modifiers: true,
                formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
                    vk_format: 44,
                    modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
                }],
            };
            rx.set_host_caps(Some(updated_caps.clone()));
            let (upd_bytes, upd_fds) = recv_msg_with_fds(client.as_raw_fd(), 4)
                .expect("recv updated host caps")
                .expect("updated host caps msg");
            assert!(upd_fds.is_empty());
            assert_eq!(
                DmabufMsg::decode(&upd_bytes),
                Some(DmabufMsg::HostCaps(updated_caps))
            );

            drop(client);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn early_connect_before_host_caps_receives_push_when_caps_arrive() {
            let dir = std::env::temp_dir().join(format!(
                "peerparty-dmabuf-late-caps-test-{}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            let rx = DmabufReceiver::create(&dir, 782, 1).expect("receiver");

            // Client connects and sends Hello before host caps are available.
            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 782, slot: 1 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            // Wait until listener has accepted the peer before setting host caps.
            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.inner.peer.lock().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(rx.inner.peer.lock().is_some(), "peer should be accepted");

            let caps = DmabufHostCaps {
                device_uuid: [0x55; 16],
                driver_uuid: [0x66; 16],
                supports_modifiers: true,
                formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
                    vk_format: 44,
                    modifiers: vec![0x0100_0000_0000_0004, DRM_FORMAT_MOD_LINEAR],
                }],
            };
            rx.set_host_caps(Some(caps.clone()));

            let (caps_bytes, caps_fds) = recv_msg_with_fds(client.as_raw_fd(), 4)
                .expect("recv late host caps")
                .expect("late host caps msg");
            assert!(caps_fds.is_empty());
            assert_eq!(
                DmabufMsg::decode(&caps_bytes),
                Some(DmabufMsg::HostCaps(caps))
            );

            drop(client);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn send_queue_preserves_framing_across_wouldblock() {
            use std::io::Read;

            let (tx, mut rx) = UnixStream::pair().expect("socketpair");
            let sndbuf: libc::c_int = 4096;
            unsafe {
                libc::setsockopt(
                    tx.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&sndbuf as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }

            let mut queue = SendQueue::new();
            queue.set_active_peer(1);
            let mut accepted = Vec::new();
            let mut hit_wouldblock = false;
            for generation in 1..=4096u32 {
                let msg = DmabufMsg::Release(DmabufRelease {
                    generation,
                    slot: (generation % 3) as u8,
                });
                match queue.send_msg(1, tx.as_raw_fd(), &msg, &[]) {
                    Ok(()) => accepted.push(generation),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        hit_wouldblock = true;
                        break;
                    }
                    Err(e) => panic!("unexpected send error: {e}"),
                }
            }
            assert!(hit_wouldblock, "expected WouldBlock when send buffer fills");

            rx.set_nonblocking(true).expect("rx nonblocking");
            let mut raw = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                match rx.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("rx read error: {e}"),
                }
            }

            let final_gen = 9999u32;
            queue
                .send_msg(
                    1,
                    tx.as_raw_fd(),
                    &DmabufMsg::Release(DmabufRelease {
                        generation: final_gen,
                        slot: 1,
                    }),
                    &[],
                )
                .expect("send after drain");
            accepted.push(final_gen);

            loop {
                match rx.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("rx read error: {e}"),
                }
            }

            let mut off = 0usize;
            let mut decoded = Vec::new();
            while off < raw.len() {
                let len = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
                let payload = &raw[off + 4..off + 4 + len];
                match DmabufMsg::decode(payload) {
                    Some(DmabufMsg::Release(r)) => decoded.push(r.generation),
                    other => panic!("unexpected or corrupt message: {other:?}"),
                }
                off += 4 + len;
            }
            assert_eq!(decoded, accepted);
        }

        #[test]
        fn send_queue_rejects_stale_peer_without_corrupting_active_pending() {
            use std::io::Read;

            let (tx1, rx1) = UnixStream::pair().expect("socketpair 1");
            drop(rx1); // Closed peer 1 would return EPIPE if written.

            let (tx2, mut rx2) = UnixStream::pair().expect("socketpair 2");
            let sndbuf: libc::c_int = 4096;
            unsafe {
                libc::setsockopt(
                    tx2.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&sndbuf as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }

            let mut queue = SendQueue::new();
            queue.set_active_peer(1);
            queue.clear_peer();
            let err = queue
                .send_msg(
                    1,
                    tx1.as_raw_fd(),
                    &DmabufMsg::Release(DmabufRelease {
                        generation: 1,
                        slot: 0,
                    }),
                    &[],
                )
                .expect_err("disconnected peer must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

            queue.set_active_peer(2);
            let mut accepted = Vec::new();
            for generation in 1..=4096u32 {
                let msg = DmabufMsg::Release(DmabufRelease {
                    generation,
                    slot: (generation % 3) as u8,
                });
                match queue.send_msg(2, tx2.as_raw_fd(), &msg, &[]) {
                    Ok(()) => accepted.push(generation),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("unexpected send error on peer 2: {e}"),
                }
            }

            // A concurrent stale send from peer 1 must neither flush peer 2's pending
            // remainder onto peer 1 nor clear peer 2's pending buffer on EPIPE.
            let stale_err = queue
                .send_msg(
                    1,
                    tx1.as_raw_fd(),
                    &DmabufMsg::Release(DmabufRelease {
                        generation: 777,
                        slot: 0,
                    }),
                    &[],
                )
                .expect_err("stale peer 1 must be rejected while peer 2 is active");
            assert_eq!(stale_err.kind(), io::ErrorKind::BrokenPipe);

            rx2.set_nonblocking(true).expect("rx2 nonblocking");
            let mut raw = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                match rx2.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("rx2 read error: {e}"),
                }
            }

            queue
                .send_msg(
                    2,
                    tx2.as_raw_fd(),
                    &DmabufMsg::Release(DmabufRelease {
                        generation: 8888,
                        slot: 2,
                    }),
                    &[],
                )
                .expect("peer 2 send after drain");
            accepted.push(8888);

            loop {
                match rx2.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("rx2 read error: {e}"),
                }
            }

            let mut off = 0usize;
            let mut decoded = Vec::new();
            while off < raw.len() {
                let len = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
                let payload = &raw[off + 4..off + 4 + len];
                match DmabufMsg::decode(payload) {
                    Some(DmabufMsg::Release(r)) => decoded.push(r.generation),
                    other => panic!("unexpected or corrupt message: {other:?}"),
                }
                off += 4 + len;
            }
            assert_eq!(decoded, accepted);
        }

        #[test]
        fn reconnect_assigns_distinct_surface_epoch_and_fences_peer_messages() {
            let dir = std::env::temp_dir().join(format!(
                "peerparty-dmabuf-epoch-test-{}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            let ring = RingBlock::create_file(&dir, 1001).expect("ring");
            let rx = DmabufReceiver::create(&dir, 1001, 0).expect("receiver");
            rx.bind_ring(Some(ring.clone()));

            // Peer 1 connects and announces generation 1.
            let c1 = UnixStream::connect(rx.sock_path()).expect("connect c1");
            let hello1 = DmabufMsg::Hello(DmabufHello { pid: 1001, slot: 0 });
            send_msg_with_fds(c1.as_raw_fd(), &hello1.encode(), &[]).expect("hello1");
            let surf = sample_surface();
            let pipes1 = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw1: Vec<RawFd> = pipes1.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(c1.as_raw_fd(), &DmabufMsg::Surface(surf).encode(), &raw1)
                .expect("surface1");

            let deadline = Instant::now() + Duration::from_secs(2);
            let s1 = loop {
                if let Some(s) = rx.surface() {
                    break s;
                }
                assert!(Instant::now() < deadline, "timed out waiting for surface 1");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert!(s1.surface_epoch > 0);
            assert!(s1.peer_id > 0);

            // Multi-monitor ref-counted import: two monitors acquire; dropping one keeps
            // FLAG_DMABUF_ACTIVE set until the second also releases.
            rx.acquire_import(s1.peer_id);
            rx.acquire_import(s1.peer_id);
            assert!(rx.is_imported());
            assert_ne!(
                ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
                0
            );
            rx.release_import(s1.peer_id);
            assert!(rx.is_imported());
            assert_ne!(
                ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
                0
            );
            rx.release_import(s1.peer_id);
            assert!(!rx.is_imported());
            assert_eq!(
                ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
                0
            );

            // Peer 1 disconnects; Peer 2 connects and reuses generation == 1.
            drop(c1);
            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.surface().is_some() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(rx.surface().is_none());

            let c2 = UnixStream::connect(rx.sock_path()).expect("connect c2");
            let hello2 = DmabufMsg::Hello(DmabufHello { pid: 1002, slot: 0 });
            send_msg_with_fds(c2.as_raw_fd(), &hello2.encode(), &[]).expect("hello2");
            let pipes2 = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw2: Vec<RawFd> = pipes2.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(c2.as_raw_fd(), &DmabufMsg::Surface(surf).encode(), &raw2)
                .expect("surface2");

            let deadline = Instant::now() + Duration::from_secs(2);
            let s2 = loop {
                if let Some(s) = rx.surface() {
                    break s;
                }
                assert!(Instant::now() < deadline, "timed out waiting for surface 2");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(s2.surface.generation, s1.surface.generation);
            assert!(s2.surface_epoch > s1.surface_epoch);
            assert_ne!(s2.peer_id, s1.peer_id);

            // Drain initial PaceRing on c2.
            let (pace_bytes, _pace_fds) = recv_msg_with_fds(c2.as_raw_fd(), 1)
                .expect("recv pace ring")
                .expect("some pace ring");
            assert_eq!(DmabufMsg::decode(&pace_bytes), Some(DmabufMsg::PaceRing));

            // Peer 2 sends a frame on reused generation == 1; a stale take_frame_for_epoch
            // for s1 must leave it intact so s2's import pass can consume it without leaking
            // the slot.
            let f2 = DmabufFrame {
                generation: 1,
                slot: 0,
                has_sync_fd: false,
                seq: 1,
            };
            let seq_before = rx.latest_seq();
            send_msg_with_fds(c2.as_raw_fd(), &DmabufMsg::Frame(f2).encode(), &[])
                .expect("send peer 2 frame");
            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.latest_seq() == seq_before && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(rx.take_frame_for_epoch(s1.surface_epoch).is_none());
            let (got_f2, _) = rx
                .take_frame_for_epoch(s2.surface_epoch)
                .expect("peer 2 frame preserved for s2 epoch");
            assert_eq!(got_f2, f2);

            // Peer 2 is imported; a stale release_import / send_release_for_peer /
            // send_surface_reject_for_peer tagged with peer 1 must be ignored.
            rx.acquire_import(s2.peer_id);
            rx.release_import(s1.peer_id);
            assert!(rx.is_imported());
            rx.send_release_for_peer(s1.peer_id, 1, 0);
            rx.send_surface_reject_for_peer(s1.peer_id, 1, true);
            rx.send_release_for_peer(s2.peer_id, 1, 2);

            let (rel_bytes, _rel_fds) = recv_msg_with_fds(c2.as_raw_fd(), 1)
                .expect("recv peer 2 release")
                .expect("some peer 2 release");
            assert_eq!(
                DmabufMsg::decode(&rel_bytes),
                Some(DmabufMsg::Release(DmabufRelease {
                    generation: 1,
                    slot: 2
                }))
            );
            drop(c2);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(unix)]
pub use imp::*;
