//! Platform-specific IPC pipe wakeup and lifetime state shared between `pipe` and `platform`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};

/// Wakes a blocked IPC listener thread during [`crate::pipe::Pipe`] teardown.
pub(crate) enum PipeWakeup {
    #[cfg(windows)]
    WinPipe(String),
    Tcp(SocketAddr),
}

impl PipeWakeup {
    pub(crate) fn tcp(addr: SocketAddr) -> Self {
        Self::Tcp(addr)
    }

    pub(crate) fn wake(&self) {
        match self {
            #[cfg(windows)]
            Self::WinPipe(name) => {
                // Non-blocking poke of both pipe ends to unblock ConnectNamedPipe;
                // CreateFileW returns immediately if no server instance is waiting.
                poke_named_pipe(&format!("{name}-up"), GENERIC_WRITE);
                poke_named_pipe(&format!("{name}-down"), GENERIC_READ);
            }
            Self::Tcp(addr) => {
                let _ = std::net::TcpStream::connect_timeout(
                    addr,
                    std::time::Duration::from_millis(200),
                );
            }
        }
    }
}

/// Platform-specific state held by [`crate::pipe::Pipe`] for the lifetime of the connection.
pub(crate) struct PipePlatformState {
    #[cfg(not(windows))]
    pub(crate) connected_id: Arc<AtomicU64>,
}

impl PipePlatformState {
    pub(crate) fn new(connected_id: Arc<AtomicU64>) -> Self {
        #[cfg(not(windows))]
        {
            Self { connected_id }
        }
        #[cfg(windows)]
        {
            let _ = connected_id;
            Self {}
        }
    }
}

#[cfg(windows)]
fn poke_named_pipe(name: &str, access: u32) {
    let wide = peerparty_rt::os::windows::wide(name);
    // SAFETY: `wide` is NUL-terminated UTF-16; optional pointer arguments are null.
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h != INVALID_HANDLE_VALUE {
        // SAFETY: `h` is a valid handle just returned by `CreateFileW`.
        unsafe { CloseHandle(h) };
    }
}
