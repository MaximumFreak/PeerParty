//! Linux host zero-copy DMA-BUF frame receiver over a Unix domain socket (`SCM_RIGHTS`).
//!
//! Receives `DmabufSurface` (DMA-BUF file descriptors) and `DmabufFrame` (optional sync
//! fence fd) messages from PeerParty's native Linux Vulkan capture layer, tracks the
//! active surface and latest frame for `vkblit`, and toggles `FLAG_DMABUF_ACTIVE` on the
//! slot's `RingBlock` only once the compositor has actually imported the DMA-BUF surface.

#[cfg(unix)]
mod wire;

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use peerparty_base::sync::Mutex;
    use peerparty_protocol::frame_ring::FLAG_DMABUF_ACTIVE;
    pub use peerparty_vk_proto::dmabuf::DmabufHostCaps;
    use peerparty_vk_proto::dmabuf::{
        DmabufFrame, DmabufMsg, DmabufRelease, DmabufSurface, DmabufSurfaceReject,
    };

    pub use super::wire::recv_msg_with_fds;
    #[cfg(test)]
    pub use super::wire::send_msg_with_fds;
    use super::wire::{MsgReader, SendQueue};
    use crate::ring::RingBlock;

    pub(super) fn token() -> String {
        peerparty_base::hex(&peerparty_base::random_array::<8>())
    }

    /// One generation of DMA-BUF capture images announced by the Vulkan capture layer.
    pub struct DmabufSurfaceSet {
        /// Surface geometry, format, modifier, and plane metadata.
        pub surface: DmabufSurface,
        /// Owned DMA-BUF file descriptors received over `SCM_RIGHTS`.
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
        imported: AtomicBool,
        active_peer_id: AtomicU64,
        next_surface_epoch: AtomicU64,
        surface_epoch: AtomicU64,
        import_refs: Mutex<(u64, usize)>,
        latest_seq: AtomicU64,
        has_surface: AtomicBool,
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
            *self.import_refs.lock() = (0, 0);
            self.imported.store(false, Ordering::Release);
            {
                let mut surface = self.surface.lock();
                *surface = None;
                self.surface_epoch.store(0, Ordering::Release);
                self.has_surface.store(false, Ordering::Release);
            }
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
                imported: AtomicBool::new(false),
                active_peer_id: AtomicU64::new(0),
                next_surface_epoch: AtomicU64::new(0),
                surface_epoch: AtomicU64::new(0),
                import_refs: Mutex::new((0, 0)),
                latest_seq: AtomicU64::new(0),
                has_surface: AtomicBool::new(false),
                surface: Mutex::new(None),
                latest_frame: Mutex::new(None),
                ring: Mutex::new(None),
                peer: Mutex::new(None),
                send_buf: Mutex::new(SendQueue::new()),
                host_caps: Mutex::new(None),
                wake: Mutex::new(None),
            });
            let bg = inner.clone();
            let Ok(thread) = std::thread::Builder::new()
                .name(format!("peerparty-dmabuf-{slot}"))
                .spawn(move || run_listener(listener, bg))
            else {
                let _ = std::fs::remove_file(&path);
                return None;
            };
            Some(Arc::new(DmabufReceiver {
                sock_path,
                inner,
                thread: Some(thread),
            }))
        }

        /// Returns the filesystem path of the bound Unix domain socket.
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

        /// Returns whether a DMA-BUF surface set is currently announced without locking.
        pub fn has_surface(&self) -> bool {
            self.inner.has_surface.load(Ordering::Acquire)
        }

        /// Returns the active DMA-BUF surface epoch (`0` when no surface is announced).
        pub fn surface_epoch(&self) -> u64 {
            self.inner.surface_epoch.load(Ordering::Acquire)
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

        /// Like [`Self::set_host_caps`], but compares against a borrowed
        /// `Option<DmabufHostCaps>` so callers skip cloning when capabilities are unchanged.
        pub fn set_host_caps_ref(&self, caps: &Option<DmabufHostCaps>) {
            let mut guard = self.inner.host_caps.lock();
            if guard.as_ref() == caps.as_ref() {
                return;
            }
            let has_caps = caps.is_some();
            *guard = caps.clone();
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

        /// Returns whether a peer stream is currently connected.
        #[cfg(test)]
        pub(super) fn has_peer(&self) -> bool {
            self.inner.peer.lock().is_some()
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
            // SAFETY: `pfd` points to a single valid `pollfd` struct with an open fd for this call.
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
            let rc = poll_readable(listener.as_raw_fd(), 250);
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

            let mut has_pending = false;
            while !inner.shutdown.load(Ordering::Acquire) {
                if !reader.has_buffered() {
                    let timeout_ms = if has_pending { 50 } else { 250 };
                    let ready = poll_readable(peer.as_raw_fd(), timeout_ms);
                    if ready == 0 {
                        if has_pending {
                            has_pending = inner
                                .send_buf
                                .lock()
                                .flush_if_pending(peer.id, peer.as_raw_fd());
                        }
                        continue;
                    }
                    if ready < 0 {
                        break;
                    }
                }
                has_pending = inner
                    .send_buf
                    .lock()
                    .flush_if_pending(peer.id, peer.as_raw_fd());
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
                            {
                                let mut surface = inner.surface.lock();
                                *surface = Some(Arc::new(DmabufSurfaceSet {
                                    surface: s,
                                    fds: fds.into_vec(),
                                    surface_epoch,
                                    peer_id: peer.id,
                                }));
                                inner.surface_epoch.store(surface_epoch, Ordering::Release);
                                inner.has_surface.store(true, Ordering::Release);
                            }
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
}

#[cfg(all(test, unix))]
pub use imp::send_msg_with_fds;
#[cfg(unix)]
pub use imp::{DmabufHostCaps, DmabufReceiver, DmabufSurfaceSet, recv_msg_with_fds};

#[cfg(all(test, unix))]
mod tests;
