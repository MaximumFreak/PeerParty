//! Windows named-pipe IPC transport, `InstancePlatform`, and shared-memory allocation helpers.

use std::os::windows::io::FromRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;

use peerparty_display::desktop::{self, Rect};
use peerparty_gfx::{frame, ring};
use peerparty_input::input_hub::InputBlock;
use peerparty_protocol::ipc::HookMsg;
use peerparty_protocol::transport::{IpcEndpoint, pipe_name};
use peerparty_rt::os::windows::owner_only;
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use crate::compositor::CompositorWindow;
use crate::instance::Viewport;
use crate::pipe::{Pipe, PipeWriter, reader};
use crate::pipe_platform::PipeWakeup;
use crate::session_launch::SessionLaunch;

struct PipePair {
    up: usize,
    down: usize,
}

impl PipePair {
    fn into_raw(mut self) -> (usize, usize) {
        let pair = (self.up, self.down);
        self.up = 0;
        self.down = 0;
        pair
    }
}

impl Drop for PipePair {
    fn drop(&mut self) {
        if self.up != 0 {
            // SAFETY: `self.up` is an owned non-zero pipe handle not yet closed or moved out.
            unsafe { CloseHandle(self.up as _) };
            self.up = 0;
        }
        if self.down != 0 {
            // SAFETY: `self.down` is an owned non-zero pipe handle not yet closed or moved out.
            unsafe { CloseHandle(self.down as _) };
            self.down = 0;
        }
    }
}

fn make_pair(name: &str, first: bool) -> Option<PipePair> {
    let up = make(&format!("{name}-up"), PIPE_ACCESS_INBOUND, first)?;
    let Some(down) = make(&format!("{name}-down"), PIPE_ACCESS_OUTBOUND, first) else {
        // SAFETY: `up` is an owned pipe handle just created by `make` and not wrapped in `PipePair`.
        unsafe { CloseHandle(up as _) };
        return None;
    };
    Some(PipePair { up, down })
}

impl Pipe {
    /// Creates the first pair of named pipes (so the name exists before the game starts)
    /// and waits for the hook in background threads.
    pub fn create() -> Option<Pipe> {
        let name = pipe_name(
            std::process::id(),
            &peerparty_core::inet::crypto::random_array::<8>(),
        );
        let first = make_pair(&name, true)?;
        let endpoint = IpcEndpoint::WinPipe { name: name.clone() };
        let wakeup = PipeWakeup::WinPipe(name.clone());
        Pipe::start(endpoint, wakeup, move |tx, writer, shutdown| {
            listen(name, first, tx, writer, shutdown);
        })
    }
}

/// A raw pipe handle as a usize, so it can move to its thread. `first`: fails if a pipe
/// of that name exists already (later instances join the one we made).
fn make(name: &str, access: u32, first: bool) -> Option<usize> {
    let wide = peerparty_rt::os::windows::wide(name);
    let open = access
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    let mode = PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let sd = owner_only()?;
    let sa = sd.attributes();
    // SAFETY: `wide` is NUL-terminated UTF-16 and `sa` points to a valid `SECURITY_ATTRIBUTES`
    // whose security descriptor `sd` stays alive for the duration of the call.
    let h = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            open,
            mode,
            PIPE_UNLIMITED_INSTANCES,
            65536,
            65536,
            0,
            &sa,
        )
    };
    (h != INVALID_HANDLE_VALUE).then_some(h as usize)
}

fn connect(h: usize) -> std::fs::File {
    // Fails with ERROR_PIPE_CONNECTED when the client was quicker; that's connected too.
    // SAFETY: `h` is a valid owned named-pipe server handle created by `make`.
    unsafe { ConnectNamedPipe(h as _, std::ptr::null_mut()) };
    // SAFETY: Transfers unique ownership of the valid handle `h` into `std::fs::File`.
    unsafe { std::fs::File::from_raw_handle(h as _) }
}

/// Accepts connections one after another, each on a new pair of instances.
fn listen(
    name: String,
    first: PipePair,
    tx: SyncSender<HookMsg>,
    writer: PipeWriter,
    shutdown: Arc<AtomicBool>,
) {
    let mut pair = Some(first);
    while !shutdown.load(Ordering::SeqCst) {
        let Some(p) = pair.take().or_else(|| make_pair(&name, false)) else {
            return;
        };
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        let (up, down) = p.into_raw();
        // The hook opens -up, then -down.
        let up = connect(up);
        if shutdown.load(Ordering::SeqCst) {
            // SAFETY: `down` is an owned pipe handle extracted via `into_raw` and not yet wrapped.
            unsafe { CloseHandle(down as _) };
            return;
        }
        let down = connect(down);
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        writer.replace(Box::new(down));
        let tx = tx.clone();
        let _ = std::thread::Builder::new()
            .name("peerparty-pipe-in".into())
            .spawn(move || reader(up, tx));
    }
}

pub(crate) struct InstancePlatform;

impl InstancePlatform {
    pub(crate) fn new(_pid: u32) -> Self {
        Self
    }

    pub(crate) fn detached() -> Self {
        Self
    }

    pub(crate) fn launch_pid(&self) -> u32 {
        0
    }

    pub(crate) fn active_perf_pid(&self, pid: u32) -> u32 {
        pid
    }

    pub(crate) fn has_dmabuf_surface(&self) -> bool {
        false
    }

    pub(crate) fn take_from_launch(&mut self, _launch: &mut SessionLaunch) {}

    pub(crate) fn attach_dmabuf(
        &self,
        _comp: Option<&mut CompositorWindow>,
        _slot: usize,
        _draws: bool,
        _ring: &Option<Arc<ring::RingBlock>>,
    ) {
    }
}

pub(crate) fn prefer_viewport_game_rect(_viewport: Option<&Viewport>) -> Option<Rect> {
    None
}

pub(crate) fn create_ring_block(pid: u32, pixels: bool) -> Option<Arc<ring::RingBlock>> {
    if pixels {
        ring::RingBlock::create_file(&desktop::frame_dir(), pid)
    } else {
        ring::RingBlock::create(pid)
    }
}

pub(crate) fn create_frame_shared(
    endpoint: &IpcEndpoint,
    pid: u32,
    pixels: usize,
) -> Option<frame::Shared> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => {
            frame::Shared::create_file(&desktop::frame_dir(), pid, pixels)
        }
        IpcEndpoint::WinPipe { .. } => frame::Shared::create(pid, pixels),
    }
}

pub(crate) fn create_input_block(endpoint: &IpcEndpoint, pid: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => InputBlock::create_file(&desktop::frame_dir(), pid),
        IpcEndpoint::WinPipe { .. } => InputBlock::create(pid),
    }
}

pub(crate) fn create_input_block_for_slot(endpoint: &IpcEndpoint, slot: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => {
            InputBlock::create_file_for_slot(&desktop::frame_dir(), slot)
        }
        IpcEndpoint::WinPipe { .. } => InputBlock::create_for_slot(slot),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipe::tests::exchange;

    #[test]
    fn a_pipe_name_is_taken_once() {
        let random = peerparty_core::inet::crypto::random_array::<8>;
        let name = pipe_name(std::process::id(), &random());
        assert!(
            name.starts_with(r"\\.\pipe\peerparty-")
                && name.ends_with(|c: char| c.is_ascii_hexdigit()),
            "{name}"
        );
        assert_ne!(
            name,
            pipe_name(std::process::id(), &random()),
            "two runs, two names"
        );
        // SAFETY: Test helper closes handles returned by `make` above.
        let close = |h: usize| unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _) };
        let up = format!("{name}-up");
        let a = make(&up, PIPE_ACCESS_INBOUND, true).expect("the first instance");
        // Someone else claiming to be first is refused; another instance of ours isn't.
        assert!(make(&up, PIPE_ACCESS_INBOUND, true).is_none());
        let b = make(&up, PIPE_ACCESS_INBOUND, false).expect("a second instance");
        close(a);
        close(b);
    }

    /// Messages go both ways over the named pipes, as the hook opens them (-up, then
    /// -down).
    #[test]
    fn messages_cross_the_named_pipes() {
        let pipe = Pipe::create().expect("the pipes");
        let IpcEndpoint::WinPipe { name } = &pipe.endpoint else {
            panic!("{:?}", pipe.endpoint)
        };
        assert_eq!(pipe.env_key(), "PEERPARTY_PIPE");
        assert_eq!(
            IpcEndpoint::parse(&pipe.endpoint.to_env_string()),
            Some(pipe.endpoint.clone())
        );
        let mut up = std::fs::OpenOptions::new()
            .write(true)
            .open(format!("{name}-up"))
            .unwrap();
        let down = std::fs::OpenOptions::new()
            .read(true)
            .open(format!("{name}-down"))
            .unwrap();
        exchange(&pipe, &mut up, down);
    }
}
