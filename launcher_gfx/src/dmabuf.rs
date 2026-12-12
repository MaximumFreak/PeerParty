//! Linux host zero-copy DMA-BUF frame receiver over a Unix domain socket (`SCM_RIGHTS`).
//!
//! Receives `DmabufSurface` (DMA-BUF file descriptors) and `DmabufFrame` (optional sync
//! fence fd) messages from PeerParty's native Linux Vulkan capture layer, tracks the
//! active surface and latest frame for `vkblit`, and toggles `FLAG_DMABUF_ACTIVE` on the
//! slot's `RingBlock` only once the compositor has actually imported the DMA-BUF surface.

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use peerparty_core::sync::Mutex;
    use peerparty_protocol::dmabuf::{
        DmabufFrame, DmabufHostCaps, DmabufMsg, DmabufRelease, DmabufSurface, DmabufSurfaceReject,
        MAX_MSG_BYTES,
    };
    use peerparty_protocol::frame_ring::{FLAG_DMABUF_ACTIVE, SLOTS};

    use crate::ring::RingBlock;

    const MAX_WIRE_PAYLOAD: usize = 4096;
    const MAX_WIRE_FDS: usize = 16;

    fn token() -> String {
        peerparty_core::inet::crypto::random_array::<8>().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn send_msg_with_fds_flags(fd: RawFd, payload: &[u8], fds: &[RawFd], flags: libc::c_int) -> io::Result<()> {
        if payload.is_empty() || payload.len() > MAX_WIRE_PAYLOAD || fds.len() > MAX_WIRE_FDS {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "dmabuf message out of bounds"));
        }
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(payload);

        let fds_bytes = std::mem::size_of_val(fds);
        let cmsg_space = if fds.is_empty() { 0 } else { unsafe { libc::CMSG_SPACE(fds_bytes as u32) as usize } };
        let mut ctrl = vec![0u64; cmsg_space.div_ceil(8)];

        let mut sent = 0usize;
        while sent < frame.len() {
            let mut iov = libc::iovec {
                iov_base: frame[sent..].as_ptr() as *mut libc::c_void,
                iov_len: frame.len() - sent,
            };
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;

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
                    std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(cmsg), fds_bytes);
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
                return Err(io::Error::new(io::ErrorKind::WriteZero, "sendmsg wrote 0 bytes"));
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

    fn recv_chunk_with_fds(
        fd: RawFd,
        buf: &mut [u8],
        fds: &mut Vec<OwnedFd>,
        max_fds: usize,
        allow_eof: bool,
    ) -> io::Result<Option<usize>> {
        // Reserve room for a few extra fds so unexpected excess fds are received and closed
        // cleanly instead of being truncated by the kernel.
        let cap_fds = max_fds.min(MAX_WIRE_FDS) + 4;
        let cmsg_space = unsafe { libc::CMSG_SPACE((cap_fds * std::mem::size_of::<RawFd>()) as u32) as usize };
        let mut ctrl = vec![0u64; cmsg_space.div_ceil(8)];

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
                    if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                        let hdr_len = libc::CMSG_LEN(0) as usize;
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
                                fds.push(OwnedFd::from_raw_fd(raw));
                            }
                        }
                    }
                    cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
                }
            }

            if (msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC)) != 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "dmabuf recvmsg truncated"));
            }
            if fds.len() > max_fds {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "dmabuf recvmsg exceeded max_fds"));
            }
            if n == 0 {
                return if allow_eof {
                    Ok(None)
                } else {
                    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "dmabuf stream truncated"))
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
        let mut fds = Vec::new();
        let mut len_buf = [0u8; 4];
        let mut got = 0usize;
        while got < 4 {
            let chunk = recv_chunk_with_fds(fd, &mut len_buf[got..], &mut fds, max_fds, got == 0);
            match if got == 0 { chunk? } else { chunk.map_err(map_mid_frame_err)? } {
                None => return Ok(None),
                Some(n) => got += n,
            }
        }
        let payload_len = u32::from_le_bytes(len_buf) as usize;
        if payload_len == 0 || payload_len > MAX_WIRE_PAYLOAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid dmabuf message length"));
        }
        let mut payload = vec![0u8; payload_len];
        let mut read = 0usize;
        while read < payload_len {
            let Some(n) = recv_chunk_with_fds(fd, &mut payload[read..], &mut fds, max_fds, false)
                .map_err(map_mid_frame_err)?
            else {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "dmabuf payload truncated"));
            };
            read += n;
        }
        Ok(Some((payload, fds)))
    }

    /// One generation of DMA-BUF capture images announced by the Vulkan capture layer.
    pub struct DmabufSurfaceSet {
        pub surface: DmabufSurface,
        pub fds: Vec<OwnedFd>,
    }

    type WakeFn = Arc<dyn Fn() + Send + Sync>;

    struct ReceiverInner {
        slot: u32,
        shutdown: AtomicBool,
        active: AtomicBool,
        imported: AtomicBool,
        latest_seq: AtomicU64,
        surface: Mutex<Option<Arc<DmabufSurfaceSet>>>,
        latest_frame: Mutex<Option<(DmabufFrame, Option<OwnedFd>)>>,
        ring: Mutex<Option<Arc<RingBlock>>>,
        peer: Mutex<Option<Arc<UnixStream>>>,
        send_lock: Mutex<()>,
        host_caps: Mutex<Option<DmabufHostCaps>>,
        wake: Mutex<Option<WakeFn>>,
    }

    impl ReceiverInner {
        fn send_on_peer(&self, peer: &UnixStream, payload: &[u8]) {
            let _guard = self.send_lock.lock();
            let _ = send_msg_with_fds_flags(
                peer.as_raw_fd(),
                payload,
                &[],
                libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
            );
        }

        fn fire_wake(&self) {
            let cb = self.wake.lock().clone();
            if let Some(f) = cb {
                f();
            }
        }

        fn clear_on_disconnect(&self) {
            *self.peer.lock() = None;
            self.active.store(false, Ordering::Release);
            self.imported.store(false, Ordering::Release);
            *self.surface.lock() = None;
            *self.latest_frame.lock() = None;
            if let Some(ring) = self.ring.lock().as_ref() {
                ring.header().set_flag(FLAG_DMABUF_ACTIVE, false);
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

    fn send_release_on(inner: &ReceiverInner, peer: &UnixStream, generation: u32, slot: u8) {
        let payload = DmabufMsg::Release(DmabufRelease { generation, slot }).encode();
        inner.send_on_peer(peer, &payload);
    }

    fn send_host_caps_on(inner: &ReceiverInner, peer: &UnixStream, caps: &DmabufHostCaps) {
        let payload = DmabufMsg::HostCaps(caps.clone()).encode();
        inner.send_on_peer(peer, &payload);
    }

    fn send_surface_reject_on(inner: &ReceiverInner, peer: &UnixStream, generation: u32, force_linear: bool) {
        let payload = DmabufMsg::SurfaceReject(DmabufSurfaceReject { generation, force_linear }).encode();
        inner.send_on_peer(peer, &payload);
    }

    fn send_latest_pace_ring_on(inner: &ReceiverInner, peer: &UnixStream) {
        let _guard = inner.send_lock.lock();
        let Some(ring) = inner.ring.lock().clone() else { return };
        let Some(fd) = ring.file_raw_fd() else { return };
        let payload = DmabufMsg::PaceRing.encode();
        let _ = send_msg_with_fds_flags(
            peer.as_raw_fd(),
            &payload,
            &[fd],
            libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
        );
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
                latest_seq: AtomicU64::new(0),
                surface: Mutex::new(None),
                latest_frame: Mutex::new(None),
                ring: Mutex::new(None),
                peer: Mutex::new(None),
                send_lock: Mutex::new(()),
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
            Some(Arc::new(DmabufReceiver { sock_path, inner, thread: Some(thread) }))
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
            if let Some(old) = guard.take() {
                old.header().set_flag(FLAG_DMABUF_ACTIVE, false);
            }
            if let Some(new_ring) = &ring {
                let imported = self.inner.imported.load(Ordering::Acquire);
                new_ring.header().set_flag(FLAG_DMABUF_ACTIVE, imported);
            }
            let has_ring = ring.is_some();
            *guard = ring;
            drop(guard);
            if has_ring
                && let Some(peer) = self.inner.peer.lock().clone()
            {
                send_latest_pace_ring_on(&self.inner, &peer);
            }
        }

        /// Updates whether `vkblit` has actively imported the current DMA-BUF surface and
        /// reflects that state into `FLAG_DMABUF_ACTIVE` on the bound `RingBlock`.
        pub fn set_imported(&self, imported: bool) {
            self.inner.imported.store(imported, Ordering::Release);
            if let Some(ring) = self.inner.ring.lock().as_ref() {
                let was = ring.header().set_flag(FLAG_DMABUF_ACTIVE, imported);
                if was && !imported {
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
            self.inner.latest_frame.lock().take()
        }

        /// Monotonic counter incremented on every incoming `DmabufFrame` for fast dirty checks.
        pub fn latest_seq(&self) -> u64 {
            self.inner.latest_seq.load(Ordering::Acquire)
        }

        /// Best-effort non-blocking write of `DmabufMsg::Release` to the active peer stream.
        pub fn send_release(&self, generation: u32, slot: u8) {
            let Some(peer) = self.inner.peer.lock().clone() else { return };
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
            *guard = caps.clone();
            drop(guard);
            if let Some(c) = caps
                && let Some(peer) = self.inner.peer.lock().clone()
            {
                send_host_caps_on(&self.inner, &peer, &c);
            }
        }

        /// Best-effort non-blocking write of `DmabufMsg::SurfaceReject` to ask the layer
        /// to recreate a rejected non-linear surface with `DRM_FORMAT_MOD_LINEAR`.
        pub fn send_surface_reject(&self, generation: u32, force_linear: bool) {
            let Some(peer) = self.inner.peer.lock().clone() else { return };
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
            if let Some(ring) = self.inner.ring.lock().as_ref() {
                ring.header().set_flag(FLAG_DMABUF_ACTIVE, false);
            }
        }
    }

    fn poll_readable(fd: RawFd, timeout_ms: i32) -> i32 {
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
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
        while !inner.shutdown.load(Ordering::Acquire) {
            let rc = poll_readable(listener.as_raw_fd(), 50);
            if rc <= 0 {
                continue;
            }
            let stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => continue,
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
            let peer = Arc::new(stream);
            *inner.peer.lock() = Some(peer.clone());

            while !inner.shutdown.load(Ordering::Acquire) {
                let ready = poll_readable(peer.as_raw_fd(), 50);
                if ready == 0 {
                    continue;
                }
                if ready < 0 {
                    break;
                }
                match recv_msg_with_fds(peer.as_raw_fd(), SLOTS.max(1)) {
                    Ok(None) => break,
                    Ok(Some((payload, fds))) => {
                        if payload.len() > MAX_MSG_BYTES {
                            break;
                        }
                        let Some(msg) = DmabufMsg::decode(&payload) else {
                            break;
                        };
                        if fds.len() != msg.expected_fds() {
                            continue;
                        }
                        match msg {
                            DmabufMsg::Hello(h) => {
                                if !logged_hello {
                                    logged_hello = true;
                                    eprintln!("peerparty: dmabuf: slot {} connected (pid {}, slot {})", inner.slot, h.pid, h.slot);
                                }
                                if let Some(caps) = inner.host_caps.lock().clone() {
                                    send_host_caps_on(&inner, &peer, &caps);
                                }
                                send_latest_pace_ring_on(&inner, &peer);
                            }
                            DmabufMsg::Surface(s) => {
                                if let Some((old_frame, _)) = inner.latest_frame.lock().take() {
                                    send_release_on(&inner, &peer, old_frame.generation, old_frame.slot);
                                }
                                *inner.surface.lock() = Some(Arc::new(DmabufSurfaceSet { surface: s, fds }));
                                inner.active.store(true, Ordering::Release);
                                inner.fire_wake();
                            }
                            DmabufMsg::Frame(f) => {
                                let sync_fd = fds.into_iter().next();
                                if let Some((old_frame, _)) = inner.latest_frame.lock().replace((f, sync_fd))
                                    && (old_frame.generation != f.generation || old_frame.slot != f.slot)
                                {
                                    send_release_on(&inner, &peer, old_frame.generation, old_frame.slot);
                                }
                                inner.latest_seq.fetch_add(1, Ordering::AcqRel);
                                inner.fire_wake();
                            }
                            DmabufMsg::Release(_)
                            | DmabufMsg::HostCaps(_)
                            | DmabufMsg::SurfaceReject(_)
                            | DmabufMsg::PaceRing => {}
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => continue,
                    Err(_) => break,
                }
            }
            inner.clear_on_disconnect();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use peerparty_protocol::dmabuf::{
            DRM_FORMAT_MOD_LINEAR, DmabufHello, DmabufPlane, MAX_PLANES,
        };
        use peerparty_protocol::frame_ring::COLOR_SPACE_SRGB;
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
            planes[0] = DmabufPlane { offset: 0, stride: 1280 * 4 };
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

            let frame = DmabufMsg::Frame(DmabufFrame { generation: 1, slot: 2, has_sync_fd: true, seq: 42 });
            let sync = make_pipe_fd();
            send_msg_with_fds(a.as_raw_fd(), &frame.encode(), &[sync.as_raw_fd()]).expect("send frame");

            let (payload, rx_sync) = recv_msg_with_fds(b.as_raw_fd(), SLOTS)
                .expect("recv frame")
                .expect("some frame");
            assert_eq!(DmabufMsg::decode(&payload), Some(frame));
            assert_eq!(rx_sync.len(), 1);
        }

        #[test]
        fn receiver_handles_surface_frame_and_ring_flag() {
            let dir = std::env::temp_dir().join(format!("peerparty-dmabuf-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let ring = RingBlock::create_file(&dir, 777).expect("ring");
            let rx = DmabufReceiver::create(&dir, 777, 0).expect("receiver");
            rx.bind_ring(Some(ring.clone()));
            assert_eq!(ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE, 0);

            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 777, slot: 0 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            let surf = sample_surface();
            let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Surface(surf).encode(), &raw_fds).expect("send surface");

            let sync = make_pipe_fd();
            let frame = DmabufFrame { generation: 1, slot: 1, has_sync_fd: true, seq: 7 };
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Frame(frame).encode(), &[sync.as_raw_fd()]).expect("send frame");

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
            assert_eq!(ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE, 0);
            rx.set_imported(true);
            assert_ne!(ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE, 0);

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
            assert_eq!(DmabufMsg::decode(&rel_bytes), Some(DmabufMsg::Release(DmabufRelease { generation: 1, slot: 1 })));
            assert!(rel_fds.is_empty());

            // Disconnect clears FLAG_DMABUF_ACTIVE and surface state.
            drop(client);
            let deadline = Instant::now() + Duration::from_secs(2);
            while (ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE) != 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE, 0);
            assert!(rx.surface().is_none());

            let sock_path = rx.sock_path().to_string();
            drop(rx);
            assert!(!Path::new(&sock_path).exists(), "socket removed on drop");
            drop(ring);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn listener_releases_overwritten_and_surface_replaced_frames() {
            let dir = std::env::temp_dir().join(format!("peerparty-dmabuf-rel-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let rx = DmabufReceiver::create(&dir, 778, 0).expect("receiver");

            let client = UnixStream::connect(rx.sock_path()).expect("connect");
            let hello = DmabufMsg::Hello(DmabufHello { pid: 778, slot: 0 });
            send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

            let surf1 = sample_surface();
            let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Surface(surf1).encode(), &raw_fds)
                .expect("send surface 1");

            // Frame 0 on slot 0 is overwritten by Frame 1 on slot 1 before take_frame().
            let f0 = DmabufFrame { generation: 1, slot: 0, has_sync_fd: false, seq: 1 };
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Frame(f0).encode(), &[]).expect("send f0");
            let deadline = Instant::now() + Duration::from_secs(2);
            while rx.latest_seq() < 1 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(rx.latest_seq(), 1);

            let f1 = DmabufFrame { generation: 1, slot: 1, has_sync_fd: false, seq: 2 };
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Frame(f1).encode(), &[]).expect("send f1");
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
                Some(DmabufMsg::Release(DmabufRelease { generation: 1, slot: 0 }))
            );

            // Replacing active surface while f1 (slot 1) is unconsumed must also release slot 1.
            let mut surf2 = sample_surface();
            surf2.generation = 2;
            let pipes2 = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
            let raw_fds2: Vec<RawFd> = pipes2.iter().map(AsRawFd::as_raw_fd).collect();
            send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Surface(surf2).encode(), &raw_fds2)
                .expect("send surface 2");

            let (rel_bytes2, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv release for surface-replaced frame")
                .expect("some release");
            assert_eq!(
                DmabufMsg::decode(&rel_bytes2),
                Some(DmabufMsg::Release(DmabufRelease { generation: 1, slot: 1 }))
            );
            assert!(rx.take_frame().is_none());

            drop(client);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn listener_sends_host_caps_on_hello_and_forwards_surface_reject() {
            let dir = std::env::temp_dir().join(format!("peerparty-dmabuf-caps-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let rx = DmabufReceiver::create(&dir, 779, 0).expect("receiver");
            let caps = DmabufHostCaps {
                device_uuid: [0x42; 16],
                driver_uuid: [0x24; 16],
                supports_modifiers: true,
                formats: vec![peerparty_protocol::dmabuf::DmabufFormatModifiers {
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
            assert_eq!(DmabufMsg::decode(&caps_bytes), Some(DmabufMsg::HostCaps(caps)));

            rx.send_surface_reject(5, true);
            let (rej_bytes, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
                .expect("recv surface reject")
                .expect("some reject");
            assert_eq!(
                DmabufMsg::decode(&rej_bytes),
                Some(DmabufMsg::SurfaceReject(DmabufSurfaceReject { generation: 5, force_linear: true }))
            );

            drop(client);
            drop(rx);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn recv_msg_with_fds_fails_closed_on_mid_frame_timeout() {
            use std::io::Write;

            let (mut writer, reader) = UnixStream::pair().expect("socketpair");
            reader.set_read_timeout(Some(Duration::from_millis(20))).expect("timeout");

            // Write a 4-byte length prefix claiming 16 bytes, plus only 2 payload bytes.
            writer.write_all(&16u32.to_le_bytes()).expect("write len");
            writer.write_all(&[0xaa, 0xbb]).expect("write partial payload");

            let err = recv_msg_with_fds(reader.as_raw_fd(), 1).expect_err("mid-frame timeout must fail");
            assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        }

        #[test]
        fn concurrent_host_sends_preserve_message_framing() {
            let dir = std::env::temp_dir().join(format!("peerparty-dmabuf-conc-test-{}", std::process::id()));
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
    }
}

#[cfg(unix)]
pub use imp::*;
