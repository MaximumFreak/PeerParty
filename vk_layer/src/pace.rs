//! Cross-process Linux `futex(FUTEX_WAIT)` VBlank and FPS-cap frame pacing for the
//! native Vulkan capture layer (`libpeerparty_vk_layer.so`).
//!
//! Receives the slot's shared-memory `RingBlock` fd over `PEERPARTY_DMABUF_SOCK` via
//! `SCM_RIGHTS` (`DmabufMsg::PaceRing`), maps `RingHeader` read-only with `MAP_SHARED`,
//! and paces `vkQueuePresentKHR` against compositor presents, hidden-pane throttling,
//! and explicit FPS caps with zero polling.

use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr;
use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{BLOCK_SIZE, RingHeader};

/// Background tick interval while this copy's pane is hidden behind a zoomed pane (20 FPS).
const HIDDEN_INTERVAL_US: u64 = 50_000;
/// Snap window (2 ms): when both compositor sync and an FPS cap are active, finish the
/// wait once within 2 ms of the target so the frame lands on the upcoming VBlank.
const VBLANK_SNAP_US: u64 = 2_000;

/// Maximum time a single VBlank wait may block so a stalled compositor can never deadlock
/// a game; scales with `RingHeader::sync_divisor` (`1` -> 35 ms, `2` -> 70 ms, `3` -> 105 ms).
#[inline]
fn pace_timeout_ms(divisor: u8) -> u32 {
    35 * u32::from(divisor.clamp(1, 4))
}

#[inline]
fn mono_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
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

unsafe impl Send for PaceRing {}
unsafe impl Sync for PaceRing {}

impl PaceRing {
    /// Maps `RingHeader` read-only from an `SCM_RIGHTS` file descriptor sent by the host.
    /// Returns `None` if `fstat`/`mmap` fails, the file is shorter than `BLOCK_SIZE`, or
    /// the header magic/version is invalid.
    pub(crate) fn from_fd(fd: OwnedFd) -> Option<Self> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0
            || st.st_size < BLOCK_SIZE as libc::off_t
        {
            return None;
        }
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
        let valid = unsafe { RingHeader::from_raw(ptr as *const u8, BLOCK_SIZE) }
            .is_some_and(|h| h.valid());
        if !valid {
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
    pub(crate) fn header(&self) -> &RingHeader {
        unsafe { RingHeader::from_raw(self.ptr, self.len) }.expect("validated PaceRing header")
    }
}

impl Drop for PaceRing {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
    }
}

/// Per-device frame pacer invoked after `vkQueuePresentKHR` (outside `DeviceState::inner`).
#[derive(Default)]
pub(crate) struct FramePacer {
    last_presents: u64,
    next_frame_us: u64,
    last_interval_us: u64,
}

impl FramePacer {
    fn wait_vblank(&mut self, h: &RingHeader) {
        let now = h.presents.load(Ordering::Acquire);
        if now != self.last_presents {
            self.last_presents = now;
            return;
        }
        let timeout_us = u64::from(pace_timeout_ms(h.sync_divisor())) * 1_000;
        let deadline = mono_us().saturating_add(timeout_us);
        loop {
            let seq = h.pace_seq();
            if h.presents.load(Ordering::Acquire) != self.last_presents
                || !h.dmabuf_active()
                || !h.sync_active()
                || h.hidden()
                || h.pace_us() > 0
            {
                break;
            }
            let rem = deadline.saturating_sub(mono_us());
            if rem == 0 {
                break;
            }
            futex_wait_us(h.pace_seq_ptr(), seq, rem);
        }
        self.last_presents = h.presents.load(Ordering::Acquire);
    }

    /// Paces this copy to the compositor's refresh boundary, an explicit FPS cap, or the
    /// 20 FPS background throttle while hidden behind a zoomed pane.
    ///
    /// Active only while `FLAG_DMABUF_ACTIVE` is set so `vk_layer` and `hook_video`
    /// remain strictly mutually exclusive (preventing double-pacing during startup or
    /// CPU-readback fallback).
    pub(crate) fn pace(&mut self, ring: &PaceRing) {
        let h = ring.header();
        if !h.dmabuf_active() {
            self.next_frame_us = 0;
            self.last_interval_us = 0;
            return;
        }
        let sync = h.sync_active();
        let hidden = h.hidden();
        let cap_us = u64::from(h.pace_us());
        if !sync && !hidden && cap_us == 0 {
            self.next_frame_us = 0;
            self.last_interval_us = 0;
            return;
        }
        if sync && !hidden && cap_us == 0 {
            self.next_frame_us = 0;
            self.last_interval_us = 0;
            self.wait_vblank(h);
            return;
        }
        let interval = if hidden { HIDDEN_INTERVAL_US } else { cap_us };
        let now = mono_us();
        let prev = if self.last_interval_us == interval {
            self.next_frame_us
        } else {
            0
        };
        self.last_interval_us = interval;
        if prev == 0 {
            if sync && !hidden {
                self.wait_vblank(h);
            }
            self.next_frame_us = mono_us();
            return;
        }
        let target = prev.saturating_add(interval);
        if now < target {
            loop {
                let cur = mono_us();
                if cur >= target {
                    break;
                }
                let rem = target - cur;
                if sync && !hidden && rem <= VBLANK_SNAP_US {
                    break;
                }
                let seq = h.pace_seq();
                if hidden && !h.hidden() {
                    self.next_frame_us = 0;
                    self.last_presents = h.presents.load(Ordering::Acquire);
                    return;
                }
                if !hidden && h.pace_us() == 0 {
                    self.next_frame_us = 0;
                    self.last_presents = h.presents.load(Ordering::Acquire);
                    return;
                }
                let max_slice_ms = if hidden {
                    50
                } else if sync {
                    pace_timeout_ms(h.sync_divisor())
                } else {
                    50
                };
                futex_wait_us(
                    h.pace_seq_ptr(),
                    seq,
                    rem.min(u64::from(max_slice_ms) * 1_000),
                );
                if hidden && !h.hidden() {
                    self.next_frame_us = 0;
                    self.last_presents = h.presents.load(Ordering::Acquire);
                    return;
                }
                if !hidden && h.pace_us() == 0 {
                    self.next_frame_us = 0;
                    self.last_presents = h.presents.load(Ordering::Acquire);
                    return;
                }
            }
        }
        let done = mono_us();
        self.next_frame_us = if done.saturating_sub(target) > interval {
            done
        } else {
            target
        };
        self.last_presents = h.presents.load(Ordering::Acquire);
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

    unsafe impl Send for TestHostRing {}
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
            let dup = unsafe { libc::dup(file.as_raw_fd()) };
            assert!(dup >= 0);
            let pace = PaceRing::from_fd(unsafe { OwnedFd::from_raw_fd(dup) }).expect("map pace");
            (host, pace)
        }

        fn header(&self) -> &RingHeader {
            unsafe { RingHeader::from_raw(self.ptr, BLOCK_SIZE) }.unwrap()
        }

        fn signal_pace(&self) {
            self.header().bump_pace_seq();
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
        let dup = unsafe { libc::dup(f.as_raw_fd()) };
        assert!(dup >= 0);
        assert!(PaceRing::from_fd(unsafe { OwnedFd::from_raw_fd(dup) }).is_none());
        let _ = std::fs::remove_file(&short_path);
    }
}
