//! The launcher's end of the control connection to the hook in the game (hook/src/ipc.rs):
//! one line of JSON per message (`peerparty_protocol::ipc`: `HookMsg` up, `HostMsg`
//! down), over one of two transports (`IpcEndpoint`):
//!
//! - Named pipes, the default: two one-way pipes, `<name>-up` (the hook's messages) and
//!   `<name>-down` (our commands). The game's process gets the name in `PEERPARTY_PIPE`.
//! - Loopback TCP with a token (`create_tcp`), for where a named pipe can't reach (a
//!   Linux launcher and a game under Wine), asked for with `PEERPARTY_IPC=tcp` in the
//!   launcher's environment. The game's process gets it in `PEERPARTY_IPC`.
//!
//! More than one process can connect over a run, one after another: a starter program
//! (Unreal's bootstrap exe, a packaged game's first program) connects, then hands over
//! to the game it starts (hook/src/child.rs). Each connection gets a fresh pair of pipe
//! instances (or its own socket); messages from all of them arrive on `rx` (the state
//! names its pid), and commands go to the newest.
//!
//! The pipes are this PC's and this run's alone: their name ends in random digits (the
//! game's process gets it in its environment), the first instance of each must be the
//! first pipe of that name (another program can't have made one for the game to connect
//! to instead), and other PCs can't connect to them. Only this user's processes (and
//! the system) may open them (`owner_only`), and a line longer than MAX_HOOK_LINE ends
//! the connection rather than growing without end. The hook checks that the pipe's
//! server is the launcher the name says (its pid). The TCP transport listens on loopback
//! only and keeps a connection only once it has sent the run's token (transport.rs).

use peerparty_core::sync::Mutex;
use std::io::{BufReader, Read, Write};
use std::net::SocketAddr;
#[cfg(windows)]
use std::os::windows::io::FromRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

/// Monotonic sequence bumped each time an IPC reader thread enqueues a `HookMsg`,
/// paired with `desktop::notify_input()` so `SessionHost::step()` wakes with 0 ms latency.
static HOOK_MSG_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn hook_msg_seq() -> u64 {
    HOOK_MSG_SEQ.load(Ordering::Acquire)
}

use peerparty_protocol::ipc::{HookMsg, HostMsg, MAX_HOOK_LINE, read_line_capped};
use peerparty_protocol::json::Json;
#[cfg(windows)]
use peerparty_protocol::transport::pipe_name;
use peerparty_protocol::transport::{IpcEndpoint, IpcStreams, TcpIpcServer, token_from_bytes};
#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    PIPE_ACCESS_OUTBOUND,
};
#[cfg(windows)]
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

#[cfg(windows)]
use crate::backend::windows::owner_only;

/// Where commands go: the newest connection's writing end.
type Current = Arc<Mutex<Option<Box<dyn Write + Send>>>>;

enum Wakeup {
    #[cfg(windows)]
    WinPipe(String),
    Tcp(SocketAddr),
}

pub struct Pipe {
    /// Where the hook connects: it goes in the game's environment, in `env_key`.
    pub endpoint: IpcEndpoint,
    pub rx: Receiver<HookMsg>,
    tx: Sender<String>,
    shutdown: Arc<AtomicBool>,
    wakeup: Wakeup,
    #[cfg(unix)]
    current: Current,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        match &self.wakeup {
            #[cfg(windows)]
            Wakeup::WinPipe(name) => {
                // Non-blocking poke of both pipe ends to unblock ConnectNamedPipe;
                // CreateFileW returns immediately if no server instance is waiting.
                poke_named_pipe(&format!("{name}-up"), GENERIC_WRITE);
                poke_named_pipe(&format!("{name}-down"), GENERIC_READ);
            }
            Wakeup::Tcp(addr) => {
                let _ = std::net::TcpStream::connect_timeout(
                    addr,
                    std::time::Duration::from_millis(200),
                );
            }
        }
    }
}

/// Commands to the hook from another thread than the one reading `rx` (Linux's
/// `--invite`, backend/linux/control.rs).
#[cfg(unix)]
pub struct Commands {
    tx: Sender<String>,
    current: Current,
}

#[cfg(unix)]
impl Commands {
    /// Sends `msg` to the newest connection; whether there is one.
    pub fn send(&self, msg: &HostMsg) -> bool {
        let connected = self.current.lock().is_some();
        connected && self.tx.send(msg.to_line()).is_ok()
    }
}

impl Pipe {
    /// The connection for a game: on Windows, loopback TCP when the game's
    /// `PEERPARTY_IPC` (`ipc`) asks for it (`tcp`: where the game can't reach a named
    /// pipe), else named pipes; elsewhere (a game under Wine) loopback TCP.
    pub fn for_game(ipc: Option<&std::ffi::OsStr>) -> Option<Pipe> {
        #[cfg(windows)]
        {
            let tcp = ipc.is_some_and(|v| v.to_string_lossy().trim().eq_ignore_ascii_case("tcp"));
            if tcp {
                Pipe::create_tcp().or_else(Pipe::create)
            } else {
                Pipe::create()
            }
        }
        #[cfg(not(windows))]
        {
            let _ = ipc;
            Pipe::create_tcp()
        }
    }

    /// Creates the first pair of named pipes (so the name exists before the game starts)
    /// and waits for the hook in background threads.
    #[cfg(windows)]
    pub fn create() -> Option<Pipe> {
        let name = pipe_name(
            std::process::id(),
            &peerparty_core::inet::crypto::random_array::<8>(),
        );
        let first = (
            make(&format!("{name}-up"), PIPE_ACCESS_INBOUND, true)?,
            make(&format!("{name}-down"), PIPE_ACCESS_OUTBOUND, true)?,
        );
        let endpoint = IpcEndpoint::WinPipe { name: name.clone() };
        let wakeup = Wakeup::WinPipe(name.clone());
        Pipe::start(endpoint, wakeup, move |tx, current, shutdown| {
            listen(name, first, tx, current, shutdown)
        })
    }

    /// Listens on a free port of 127.0.0.1 instead, for connections that open with this
    /// run's random token.
    pub fn create_tcp() -> Option<Pipe> {
        let server = TcpIpcServer::bind(&token_from_bytes(
            &peerparty_core::inet::crypto::random_array::<16>(),
        ))
        .ok()?;
        let addr = server.local_addr().ok()?;
        let endpoint = server.endpoint().ok()?;
        Pipe::start(endpoint, Wakeup::Tcp(addr), move |tx, current, shutdown| {
            listen_tcp(server, tx, current, shutdown)
        })
    }

    fn start(
        endpoint: IpcEndpoint,
        wakeup: Wakeup,
        listen: impl FnOnce(Sender<HookMsg>, Current, Arc<AtomicBool>) + Send + 'static,
    ) -> Option<Pipe> {
        let (in_tx, rx) = mpsc::channel();
        let (tx, out_rx) = mpsc::channel::<String>();
        let current: Current = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));
        let listen_current = current.clone();
        let listen_shutdown = shutdown.clone();
        let writer_current = current.clone();
        std::thread::Builder::new()
            .name("peerparty-pipe-listen".into())
            .spawn(move || listen(in_tx, listen_current, listen_shutdown))
            .ok()?;
        std::thread::Builder::new()
            .name("peerparty-pipe-out".into())
            .spawn(move || writer(writer_current, out_rx))
            .ok()?;
        Some(Pipe {
            endpoint,
            rx,
            tx,
            shutdown,
            wakeup,
            #[cfg(unix)]
            current,
        })
    }

    /// The variable the game's process finds the endpoint in.
    pub fn env_key(&self) -> &'static str {
        match self.endpoint {
            IpcEndpoint::WinPipe { .. } => peerparty_protocol::env::PIPE,
            IpcEndpoint::TcpToken { .. } => peerparty_protocol::env::IPC,
        }
    }

    pub fn send(&self, msg: &HostMsg) {
        let _ = self.tx.send(msg.to_line());
    }

    /// A handle for sending commands from another thread.
    #[cfg(unix)]
    pub fn commands(&self) -> Commands {
        Commands {
            tx: self.tx.clone(),
            current: self.current.clone(),
        }
    }
}

/// A state's JSON as `serde_json`'s, which the overlay's `GameState` reads. 64-bit ids
/// stay exact (both keep integers as integers); a key found twice is its first, as
/// `Json::get` reads it.
pub fn to_value(v: &Json) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Int(n) => Value::from(*n),
        Json::U64(n) => Value::from(*n),
        Json::Num(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        Json::Str(s) => Value::String(s.clone()),
        Json::Arr(items) => Value::Array(items.iter().map(to_value).collect()),
        Json::Obj(pairs) => {
            let mut map = serde_json::Map::new();
            for (k, v) in pairs {
                if !map.contains_key(k) {
                    map.insert(k.clone(), to_value(v));
                }
            }
            Value::Object(map)
        }
    }
}

/// A raw pipe handle as a usize, so it can move to its thread. `first`: fails if a pipe
/// of that name exists already (later instances join the one we made).
#[cfg(windows)]
fn make(name: &str, access: u32, first: bool) -> Option<usize> {
    let wide = crate::backend::windows::wide(name);
    let open = access
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    let mode = PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let sd = owner_only()?;
    let sa = sd.attributes();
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

#[cfg(windows)]
fn connect(h: usize) -> std::fs::File {
    // Fails with ERROR_PIPE_CONNECTED when the client was quicker; that's connected too.
    unsafe { ConnectNamedPipe(h as _, std::ptr::null_mut()) };
    unsafe { std::fs::File::from_raw_handle(h as _) }
}

#[cfg(windows)]
fn poke_named_pipe(name: &str, access: u32) {
    let wide = crate::backend::windows::wide(name);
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
        unsafe { CloseHandle(h) };
    }
}

/// Accepts connections one after another, each on a new pair of instances.
#[cfg(windows)]
fn listen(
    name: String,
    first: (usize, usize),
    tx: Sender<HookMsg>,
    current: Current,
    shutdown: Arc<AtomicBool>,
) {
    let mut pair = Some(first);
    while !shutdown.load(Ordering::SeqCst) {
        let Some((up, down)) = pair.take().or_else(|| {
            Some((
                make(&format!("{name}-up"), PIPE_ACCESS_INBOUND, false)?,
                make(&format!("{name}-down"), PIPE_ACCESS_OUTBOUND, false)?,
            ))
        }) else {
            return;
        };
        if shutdown.load(Ordering::SeqCst) {
            unsafe {
                CloseHandle(up as _);
                CloseHandle(down as _);
            }
            return;
        }
        // The hook opens -up, then -down.
        let up = connect(up);
        if shutdown.load(Ordering::SeqCst) {
            unsafe { CloseHandle(down as _) };
            return;
        }
        let down = connect(down);
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        *current.lock() = Some(Box::new(down));
        let tx = tx.clone();
        let _ = std::thread::Builder::new()
            .name("peerparty-pipe-in".into())
            .spawn(move || reader(up, tx));
    }
    if let Some((up, down)) = pair {
        unsafe {
            CloseHandle(up as _);
            CloseHandle(down as _);
        }
    }
}

/// Accepts TCP connections one after another; one from off this PC, or that doesn't
/// open with the token, is dropped (`TcpIpcServer::accept`).
fn listen_tcp(
    server: TcpIpcServer,
    tx: Sender<HookMsg>,
    current: Current,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Acquire) {
        match server.accept() {
            Ok(IpcStreams { read, write }) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                *current.lock() = Some(Box::new(write));
                let tx = tx.clone();
                let _ = std::thread::Builder::new()
                    .name("peerparty-pipe-in".into())
                    .spawn(move || reader(read, tx));
            }
            // A connection refused, or one that failed its handshake: on to the next.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
            // Anything else may be the listener's own failure: no busy loop on it.
            Err(_) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

/// The hook's messages as they come; a line that isn't one this build knows is skipped.
fn reader(stream: impl Read, tx: Sender<HookMsg>) {
    let mut r = BufReader::new(stream);
    let mut line = Vec::new();
    while read_line_capped(&mut r, &mut line, MAX_HOOK_LINE) {
        if let Some(msg) = std::str::from_utf8(&line).ok().and_then(HookMsg::from_line) {
            if tx.send(msg).is_err() {
                break;
            }
            HOOK_MSG_SEQ.fetch_add(1, Ordering::Release);
            crate::host::desktop::notify_input();
        }
    }
}

fn writer(current: Current, rx: Receiver<String>) {
    for msg in rx {
        let mut cur = current.lock();
        if let Some(out) = cur.as_mut() {
            if out
                .write_all(msg.as_bytes())
                .and_then(|_| out.write_all(b"\n"))
                .and_then(|_| out.flush())
                .is_err()
            {
                *cur = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::ipc::{MAX_HOST_LINE, Notice};
    use peerparty_protocol::transport::TcpIpcClient;
    use std::time::Duration;

    #[cfg(windows)]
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
        let close = |h: usize| unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _) };
        let up = format!("{name}-up");
        let a = make(&up, PIPE_ACCESS_INBOUND, true).expect("the first instance");
        // Someone else claiming to be first is refused; another instance of ours isn't.
        assert!(make(&up, PIPE_ACCESS_INBOUND, true).is_none());
        let b = make(&up, PIPE_ACCESS_INBOUND, false).expect("a second instance");
        close(a);
        close(b);
    }

    /// The hook's side of one exchange: its messages arrive typed (a state's 64-bit id
    /// exact, a line this build doesn't know skipped), and a command comes back.
    fn exchange(pipe: &Pipe, up: &mut impl Write, down: impl Read) {
        let state =
            r#"{"t":"state","pid":4242,"pending":[{"id":18446744073709551615,"name":"Sam"}]}"#;
        let note = HookMsg::Note(Notice::cant_join("Sam")).to_line();
        up.write_all(
            format!("{state}\n{{\"t\":\"from_the_future\"}}\nnot json\n{note}\n").as_bytes(),
        )
        .unwrap();
        up.flush().unwrap();
        let next = || {
            pipe.rx
                .recv_timeout(Duration::from_secs(10))
                .expect("a message from the hook")
        };
        let HookMsg::State(v) = next() else {
            panic!("a state first")
        };
        assert_eq!(to_value(&v)["pending"][0]["id"].as_u64(), Some(u64::MAX));
        assert_eq!(to_value(&v)["pid"].as_u64(), Some(4242));
        assert_eq!(
            next(),
            HookMsg::Note(Notice::cant_join("Sam")),
            "the lines in between skipped"
        );
        // The reader is running, so the connection is the one commands go to.
        pipe.send(&HostMsg::Accept { id: u64::MAX });
        pipe.send(&HostMsg::Overlay {
            visible: true,
            why: Some("Shift+Tab".into()),
            pads_held: false,
        });
        let mut r = std::io::BufReader::new(down);
        let mut line = Vec::new();
        for want in [
            HostMsg::Accept { id: u64::MAX },
            HostMsg::Overlay {
                visible: true,
                why: Some("Shift+Tab".into()),
                pads_held: false,
            },
        ] {
            assert!(read_line_capped(&mut r, &mut line, MAX_HOST_LINE));
            assert_eq!(
                HostMsg::from_line(std::str::from_utf8(&line).unwrap()),
                Some(want)
            );
        }
    }

    /// Messages go both ways over the named pipes, as the hook opens them (-up, then
    /// -down).
    #[cfg(windows)]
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

    /// And over loopback TCP, once the token is sent; the wrong token gets nowhere.
    #[test]
    fn messages_cross_tcp_with_the_token() {
        let pipe = Pipe::create_tcp().expect("the listener");
        assert_eq!(pipe.env_key(), "PEERPARTY_IPC");
        let endpoint = IpcEndpoint::parse(&pipe.endpoint.to_env_string())
            .expect("an endpoint string the hook reads");
        let IpcEndpoint::TcpToken { addr, token } = &endpoint else {
            panic!("{endpoint:?}")
        };
        assert!(addr.ip().is_loopback() && token.len() == 32, "{endpoint:?}");
        let wrong = "0".repeat(32);
        assert!(
            TcpIpcClient::connect(*addr, &wrong, Duration::from_secs(5)).is_err(),
            "the wrong token"
        );
        let before_seq = hook_msg_seq();
        let IpcStreams { read, mut write } =
            TcpIpcClient::connect_endpoint(&endpoint, Duration::from_secs(5)).unwrap();
        exchange(&pipe, &mut write, read);
        assert!(
            hook_msg_seq() >= before_seq + 2,
            "reader thread must bump hook_msg_seq for each HookMsg to wake SessionHost"
        );
    }

    #[test]
    fn drop_stops_tcp_listener() {
        let pipe = Pipe::create_tcp().expect("the listener");
        let IpcEndpoint::TcpToken { addr, .. } = pipe.endpoint else {
            panic!("{:?}", pipe.endpoint)
        };
        drop(pipe);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("TCP listener on {addr} stayed open after Pipe::drop");
    }
}
