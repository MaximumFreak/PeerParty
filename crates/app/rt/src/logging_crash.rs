//! Async-signal-safe Unix fatal signal logger writing to the resolved shell log path.

use std::cell::UnsafeCell;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

const MAX_PATH: usize = 512;
const STATE_EMPTY: u8 = 0;
const STATE_WRITING: u8 = 1;
const STATE_READY: u8 = 2;

struct LogPathBuf(UnsafeCell<[u8; MAX_PATH]>);

// SAFETY: `LOG_PATH_STATE` enforces a single-writer `EMPTY -> WRITING -> READY`
// transition before any signal handler reads the buffer with Acquire ordering.
unsafe impl Sync for LogPathBuf {}

static LOG_PATH_BUF: LogPathBuf = LogPathBuf(UnsafeCell::new([0; MAX_PATH]));
static LOG_PATH_STATE: AtomicU8 = AtomicU8::new(STATE_EMPTY);

/// Records the resolved shell log path in a lock-free NUL-terminated buffer so the
/// async-signal-safe fatal signal handler can append a crash line without allocating.
pub(super) fn publish_path(path: &Path) {
    let bytes = OsStr::as_bytes(path.as_os_str());
    if bytes.is_empty() || bytes.len() >= MAX_PATH || bytes.contains(&0) {
        return;
    }
    if LOG_PATH_STATE
        .compare_exchange(
            STATE_EMPTY,
            STATE_WRITING,
            Ordering::Acquire,
            Ordering::Relaxed,
        )
        .is_ok()
    {
        // SAFETY: Winning the `EMPTY -> WRITING` CAS guarantees exclusive write access;
        // `bytes.len() < MAX_PATH` ensures space for `bytes` and the trailing NUL byte.
        unsafe {
            let dst = LOG_PATH_BUF.0.get() as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            *dst.add(bytes.len()) = 0;
        }
        LOG_PATH_STATE.store(STATE_READY, Ordering::Release);
    }
}

fn signal_name(sig: libc::c_int) -> &'static [u8] {
    match sig {
        libc::SIGSEGV => b"SIGSEGV",
        libc::SIGBUS => b"SIGBUS",
        libc::SIGABRT => b"SIGABRT",
        libc::SIGILL => b"SIGILL",
        libc::SIGFPE => b"SIGFPE",
        libc::SIGTERM => b"SIGTERM",
        _ => b"SIGNAL",
    }
}

fn push_bytes(buf: &mut [u8], len: &mut usize, src: &[u8]) {
    let take = src.len().min(buf.len().saturating_sub(*len));
    if let (Some(dst), Some(part)) = (buf.get_mut(*len..*len + take), src.get(..take)) {
        dst.copy_from_slice(part);
        *len += take;
    }
}

fn push_u32(buf: &mut [u8], len: &mut usize, mut v: u32) {
    let mut tmp = [0u8; 10];
    let mut n = 0usize;
    if v == 0 {
        tmp[0] = b'0';
        n = 1;
    } else {
        while v > 0
            && let Some(slot) = tmp.get_mut(n)
        {
            *slot = b'0' + (v % 10) as u8;
            v /= 10;
            n += 1;
        }
    }
    while n > 0 {
        n -= 1;
        if let (Some(dst), Some(&b)) = (buf.get_mut(*len), tmp.get(n)) {
            *dst = b;
            *len += 1;
        }
    }
}

extern "C" fn handle_fatal_signal(sig: libc::c_int) {
    if LOG_PATH_STATE.load(Ordering::Acquire) == STATE_READY {
        // SAFETY: Observing `STATE_READY` with Acquire ordering synchronizes with
        // `publish_path`'s Release store; the buffer is immutable and NUL-terminated.
        // `open`/`getpid`/`write`/`close` are async-signal-safe POSIX calls.
        unsafe {
            let path = LOG_PATH_BUF.0.get() as *const libc::c_char;
            let fd = libc::open(
                path,
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_NOFOLLOW,
                0o644 as libc::c_uint,
            );
            if fd >= 0 {
                let mut line = [0u8; 128];
                let mut n = 0usize;
                push_bytes(&mut line, &mut n, b"[shell] fatal signal ");
                push_bytes(&mut line, &mut n, signal_name(sig));
                push_bytes(&mut line, &mut n, b" (");
                push_u32(&mut line, &mut n, sig.max(0) as u32);
                push_bytes(&mut line, &mut n, b") pid=");
                push_u32(&mut line, &mut n, libc::getpid().max(0) as u32);
                push_bytes(&mut line, &mut n, b"\r\n");
                let _ = libc::write(fd, line.as_ptr().cast(), n);
                let _ = libc::close(fd);
            }
        }
    }
    // SAFETY: SA_RESETHAND restored SIG_DFL before entry, so re-raising delivers the
    // exact OS signal and exit status without recursing.
    unsafe { libc::raise(sig) };
}

pub(super) fn install_signal_handlers() {
    for sig in [
        libc::SIGSEGV,
        libc::SIGBUS,
        libc::SIGABRT,
        libc::SIGILL,
        libc::SIGFPE,
        libc::SIGTERM,
    ] {
        // SAFETY: `sa` is fully initialized (`zeroed` + `sigemptyset` + handler/flags)
        // and `handle_fatal_signal` uses only async-signal-safe operations.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle_fatal_signal as *const () as usize;
            sa.sa_flags = libc::SA_RESETHAND | libc::SA_NODEFER;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}
