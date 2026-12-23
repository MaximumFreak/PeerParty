//! Cross-process Linux `futex(FUTEX_WAIT)` VBlank and FPS-cap frame pacing for the
//! native Vulkan capture layer (`libpeerparty_vk_layer.so`).
//!
//! Receives the slot's shared-memory `RingBlock` fd over `PEERPARTY_DMABUF_SOCK` via
//! `SCM_RIGHTS` (`DmabufMsg::PaceRing`), maps `RingHeader` read-only with `MAP_SHARED`,
//! and delegates pacing state and math to [`peerparty_vk_proto::pace`].

use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr;

use peerparty_protocol::frame_ring::{BLOCK_SIZE, RingHeader};
use peerparty_vk_proto::pace::{AtomicPaceState, PaceConfig, pace_wait_cancelled};

#[inline]
fn mono_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, exclusively borrowed `libc::timespec` out-parameter.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec.max(0) as u64)
        .saturating_mul(1_000_000)
        .saturating_add((ts.tv_nsec.max(0) as u64) / 1_000)
}

#[inline]
fn futex_wait_us(addr: *const u32, expected: u32, timeout_us: u64) {
    if timeout_us == 0 {
        return;
    }
    let ts = libc::timespec {
        tv_sec: (timeout_us / 1_000_000) as libc::time_t,
        tv_nsec: ((timeout_us % 1_000_000) * 1_000) as libc::c_long,
    };
    // Must use shared `FUTEX_WAIT` (not `FUTEX_WAIT_PRIVATE`) because `RingHeader` is
    // `MAP_SHARED` across the compositor and game processes.
    // SAFETY: `addr` points to a mapped `AtomicU32` inside `PaceRing`'s `MAP_SHARED` region and `ts` lives for the syscall.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            addr,
            libc::FUTEX_WAIT,
            expected,
            &ts as *const libc::timespec,
            ptr::null::<u32>(),
            0i32,
        );
    }
}

/// Read-only `MAP_SHARED` mapping of the host compositor's `RingHeader` for one slot.
pub(crate) struct PaceRing {
    ptr: *const u8,
    len: usize,
}

// SAFETY: `PaceRing` owns an immutable read-only `MAP_SHARED` mapping whose header fields are atomic.
unsafe impl Send for PaceRing {}
// SAFETY: Concurrent reads of atomic header fields through a read-only `MAP_SHARED` mapping are sound.
unsafe impl Sync for PaceRing {}

impl PaceRing {
    /// Maps `RingHeader` read-only from an `SCM_RIGHTS` file descriptor sent by the host.
    /// Returns `None` if `fstat`/`mmap` fails, the file is shorter than `BLOCK_SIZE`, or
    /// the header magic/version is invalid.
    pub(crate) fn from_fd(fd: OwnedFd) -> Option<Self> {
        // SAFETY: `libc::stat` is a plain-old-data C struct valid as all zeroes before `fstat` populates it.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is a live `OwnedFd` and `st` is a valid mutable `libc::stat`.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0
            || st.st_size < BLOCK_SIZE as libc::off_t
        {
            return None;
        }
        // SAFETY: `fd` was verified to be at least `BLOCK_SIZE` bytes; mapping it read-only is safe.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                BLOCK_SIZE,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED || ptr.is_null() {
            return None;
        }
        // SAFETY: `mmap` succeeded for `BLOCK_SIZE` readable bytes.
        let valid = unsafe { RingHeader::from_raw(ptr as *const u8, BLOCK_SIZE) }
            .is_some_and(|h| h.valid());
        if !valid {
            // SAFETY: `ptr` was returned by `mmap` with length `BLOCK_SIZE` and is not referenced again.
            unsafe {
                libc::munmap(ptr, BLOCK_SIZE);
            }
            return None;
        }
        Some(Self {
            ptr: ptr as *const u8,
            len: BLOCK_SIZE,
        })
    }

    #[inline]
    #[expect(
        clippy::expect_used,
        reason = "PaceRing pointer and length were validated in from_fd"
    )]
    pub(crate) fn header(&self) -> &RingHeader {
        // SAFETY: `self.ptr` stays mapped for `self.len` bytes until `Drop` and was validated in `from_fd`.
        unsafe { RingHeader::from_raw(self.ptr, self.len) }.expect("validated PaceRing header")
    }
}

impl Drop for PaceRing {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` come from a successful `mmap` in `from_fd` and are unmapped once here.
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
    }
}

fn wait_vblank(h: &RingHeader, state: &AtomicPaceState) {
    state.wait_vblank_with(h, PaceConfig::LINUX, mono_us, |hdr, seq, rem| {
        futex_wait_us(hdr.pace_seq_ptr(), seq, rem);
    });
}

/// Per-device frame pacer invoked after `vkQueuePresentKHR` (outside `DeviceState::inner`).
#[derive(Default)]
pub(crate) struct FramePacer {
    state: AtomicPaceState,
}

impl FramePacer {
    /// Paces this copy to the compositor's refresh boundary, an explicit FPS cap, or the
    /// 20 FPS background throttle while hidden behind a zoomed pane.
    ///
    /// Active only while `FLAG_DMABUF_ACTIVE` is set so `vk_layer` and `hook_video`
    /// remain strictly mutually exclusive (preventing double-pacing during startup or
    /// CPU-readback fallback).
    pub(crate) fn pace(&mut self, ring: &PaceRing) {
        self.state.pace_with(
            ring.header(),
            PaceConfig::LINUX,
            mono_us,
            wait_vblank,
            |h, slice_us, hidden| {
                let seq = h.pace_seq();
                if pace_wait_cancelled(h, PaceConfig::LINUX, hidden) {
                    return;
                }
                futex_wait_us(h.pace_seq_ptr(), seq, slice_us);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::frame_ring::{
        FLAG_COMPOSITOR_LIVE, FLAG_DMABUF_ACTIVE, FLAG_HIDDEN, FLAG_SYNC_WANTED,
    };
    use std::fs::OpenOptions;
    use std::os::fd::FromRawFd;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct TestHostRing {
        ptr: *mut u8,
        path: std::path::PathBuf,
    }

    // SAFETY: Test-only `MAP_SHARED` mapping whose header fields are accessed atomically.
    unsafe impl Send for TestHostRing {}
    // SAFETY: Concurrent test access only uses atomic header operations on the mapped region.
    unsafe impl Sync for TestHostRing {}

    impl TestHostRing {
        fn new(tag: &str) -> (Arc<Self>, PaceRing) {
            let path = std::env::temp_dir()
                .join(format!("peerparty-vk-pace-{}-{tag}", std::process::id()));
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .expect("create ring file");
            file.set_len(4096).expect("size ring file");
            // SAFETY: `file` is sized to 4096 bytes and mapped for the lifetime of `TestHostRing`.
            let ptr = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    4096,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            assert_ne!(ptr, libc::MAP_FAILED);
            let host = Arc::new(Self {
                ptr: ptr as *mut u8,
                path,
            });
            host.header().init();
            // SAFETY: `file` is an open file descriptor.
            let dup = unsafe { libc::dup(file.as_raw_fd()) };
            assert!(dup >= 0);
            // SAFETY: `dup` is a freshly duplicated valid file descriptor transferred to `OwnedFd`.
            let pace = PaceRing::from_fd(unsafe { OwnedFd::from_raw_fd(dup) }).expect("map pace");
            (host, pace)
        }

        fn header(&self) -> &RingHeader {
            // SAFETY: `self.ptr` is mapped for 4096 bytes (`>= BLOCK_SIZE`) until `Drop`.
            unsafe { RingHeader::from_raw(self.ptr, BLOCK_SIZE) }.unwrap()
        }

        fn signal_pace(&self) {
            self.header().bump_pace_seq();
            // SAFETY: `pace_seq_ptr()` points to a live atomic u32 inside the `MAP_SHARED` region.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.header().pace_seq_ptr(),
                    libc::FUTEX_WAKE,
                    i32::MAX,
                    ptr::null::<libc::timespec>(),
                    ptr::null::<u32>(),
                    0i32,
                );
            }
        }
    }

    impl Drop for TestHostRing {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` was returned by `mmap(..., 4096, ...)` in `new` and is unmapped once.
            unsafe {
                libc::munmap(self.ptr as *mut libc::c_void, 4096);
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    fn vblank_pace_wakes_immediately_on_compositor_present() {
        let (host, pace) = TestHostRing::new("vblank");
        host.header().set_flag(FLAG_DMABUF_ACTIVE, true);
        host.header().set_flag(FLAG_SYNC_WANTED, true);
        host.header().set_flag(FLAG_COMPOSITOR_LIVE, true);

        let mut pacer = FramePacer::default();
        let waker = host.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            waker.header().presented();
            waker.signal_pace();
        });

        let start = Instant::now();
        pacer.pace(&pace);
        t.join().unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(8),
            "waited for present ({elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_millis(30),
            "woke before 35ms timeout ({elapsed:?})"
        );
    }

    #[test]
    fn hidden_throttle_bails_out_immediately_on_unhide() {
        let (host, pace) = TestHostRing::new("unhide");
        host.header().set_flag(FLAG_DMABUF_ACTIVE, true);
        host.header().set_flag(FLAG_HIDDEN, true);

        let mut pacer = FramePacer::default();
        // Prime first hidden frame.
        pacer.pace(&pace);

        let waker = host.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            waker.header().set_flag(FLAG_HIDDEN, false);
            waker.signal_pace();
        });

        let start = Instant::now();
        pacer.pace(&pace);
        t.join().unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(40),
            "woke promptly on unhide ({elapsed:?})"
        );
    }

    #[test]
    fn skips_pacing_when_dmabuf_inactive_and_rejects_short_fd() {
        let (host, pace) = TestHostRing::new("inactive");
        host.header().set_flag(FLAG_SYNC_WANTED, true);
        host.header().set_flag(FLAG_COMPOSITOR_LIVE, true);
        // FLAG_DMABUF_ACTIVE is false: vk_layer must not double-pace with hook_video.
        let mut pacer = FramePacer::default();
        let start = Instant::now();
        pacer.pace(&pace);
        assert!(start.elapsed() < Duration::from_millis(10));

        // Truncated/empty file must be rejected by fstat before mmap (no SIGBUS).
        let short_path =
            std::env::temp_dir().join(format!("peerparty-vk-pace-short-{}", std::process::id()));
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&short_path)
            .expect("create short file");
        // SAFETY: `f` is an open file descriptor.
        let dup = unsafe { libc::dup(f.as_raw_fd()) };
        assert!(dup >= 0);
        // SAFETY: `dup` is a freshly duplicated valid file descriptor transferred to `OwnedFd`.
        assert!(PaceRing::from_fd(unsafe { OwnedFd::from_raw_fd(dup) }).is_none());
        let _ = std::fs::remove_file(&short_path);
    }
}
