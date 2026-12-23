//! Minimal safe Unix filesystem helpers.

use std::os::unix::io::AsRawFd;

/// Attempts to acquire a non-blocking exclusive advisory lock (`flock(LOCK_EX | LOCK_NB)`)
/// on `file`. Returns `true` if the lock was acquired.
pub fn try_flock_exclusive(file: &std::fs::File) -> bool {
    // SAFETY: `file` is a live open file descriptor; `flock` only sets an advisory lock.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}
