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

use std::io::{self, BufReader, IoSlice, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use peerparty_protocol::ipc::{HookMsg, HostMsg, MAX_HOOK_LINE, read_line_capped};
use peerparty_protocol::json::Json;
use peerparty_protocol::transport::{
    IpcEndpoint, IpcStream, IpcStreams, TcpIpcServer, token_from_bytes,
};

use crate::platform::pipe::{PipePlatformState, PipeWakeup};

/// Bounded write timeout for loopback TCP IPC sockets so a stalled or suspended
/// starter/game process cannot pin the writer thread forever.
const TCP_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum number of decoded inbound hook messages queued for the host.
const INBOUND_CAP: usize = 1024;
/// Maximum number of outbound writer commands queued for the hook.
const OUTBOUND_CAP: usize = 512;

/// Monotonic sequence bumped each time an IPC reader thread enqueues a `HookMsg`,
/// paired with `desktop::notify_input()` so `SessionHost::step()` wakes with 0 ms latency.
static HOOK_MSG_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn hook_msg_seq() -> u64 {
    HOOK_MSG_SEQ.load(Ordering::Acquire)
}

struct PendingReplaceSlot {
    has: AtomicBool,
    slot: Mutex<Option<(u64, Box<dyn Write + Send>)>>,
}

impl PendingReplaceSlot {
    fn new() -> Self {
        Self {
            has: AtomicBool::new(false),
            slot: Mutex::new(None),
        }
    }

    fn take(&self) -> Option<(u64, Box<dyn Write + Send>)> {
        if !self.has.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let next = guard.take();
        self.has.store(false, Ordering::Release);
        next
    }
}

type PendingReplace = Arc<PendingReplaceSlot>;

pub(crate) enum WriterCmd {
    Replace,
    Send(String),
}

/// Handle used by listener threads to hand each newly accepted connection's writing end
/// to the writer thread without blocking on in-flight writes or a full outbound queue.
#[derive(Clone)]
pub(crate) struct PipeWriter {
    tx: SyncSender<WriterCmd>,
    next_id: Arc<AtomicU64>,
    connected_id: Arc<AtomicU64>,
    pending_replace: PendingReplace,
}

impl PipeWriter {
    pub(crate) fn replace(&self, write: Box<dyn Write + Send>) {
        let id = {
            let mut slot = self
                .pending_replace
                .slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
            self.connected_id.store(id, Ordering::Release);
            *slot = Some((id, write));
            self.pending_replace.has.store(true, Ordering::Release);
            id
        };
        match self.tx.try_send(WriterCmd::Replace) {
            // If full, the writer still has queued items to drain and checks `pending_replace`
            // on every iteration before sending the next line.
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => {
                let mut slot = self
                    .pending_replace
                    .slot
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if slot.as_ref().is_some_and(|(cur_id, _)| *cur_id == id) {
                    *slot = None;
                    self.pending_replace.has.store(false, Ordering::Release);
                }
                let _ =
                    self.connected_id
                        .compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }
}

/// Host end of the JSON-lines IPC connection to a game's injected hook.
pub struct Pipe {
    /// Where the hook connects: it goes in the game's environment, in `env_key`.
    pub endpoint: IpcEndpoint,
    /// Receiver yielding decoded [`HookMsg`] messages from connected hook processes.
    pub rx: Receiver<HookMsg>,
    pub(crate) tx: SyncSender<WriterCmd>,
    shutdown: Arc<AtomicBool>,
    wakeup: PipeWakeup,
    #[cfg_attr(
        windows,
        expect(
            dead_code,
            reason = "holds platform pipe state for connection lifetime"
        )
    )]
    pub(crate) platform: PipePlatformState,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.wakeup.wake();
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

    /// Listens on a free port of 127.0.0.1 instead, for connections that open with this
    /// run's random token.
    pub fn create_tcp() -> Option<Pipe> {
        let server = TcpIpcServer::bind(&token_from_bytes(
            &peerparty_core::crypto::random_array::<16>(),
        ))
        .ok()?;
        let addr = server.local_addr().ok()?;
        let endpoint = server.endpoint().ok()?;
        Pipe::start(
            endpoint,
            PipeWakeup::tcp(addr),
            move |tx, writer, shutdown| listen_tcp(server, tx, writer, shutdown),
        )
    }

    pub(crate) fn start(
        endpoint: IpcEndpoint,
        wakeup: PipeWakeup,
        listen: impl FnOnce(SyncSender<HookMsg>, PipeWriter, Arc<AtomicBool>) + Send + 'static,
    ) -> Option<Pipe> {
        let (in_tx, rx) = mpsc::sync_channel(INBOUND_CAP);
        let (tx, out_rx) = mpsc::sync_channel::<WriterCmd>(OUTBOUND_CAP);
        let next_id = Arc::new(AtomicU64::new(0));
        let connected_id = Arc::new(AtomicU64::new(0));
        let pending_replace: PendingReplace = Arc::new(PendingReplaceSlot::new());
        let shutdown = Arc::new(AtomicBool::new(false));
        let listen_writer = PipeWriter {
            tx: tx.clone(),
            next_id,
            connected_id: connected_id.clone(),
            pending_replace: pending_replace.clone(),
        };
        let listen_shutdown = shutdown.clone();
        let writer_connected = connected_id.clone();
        // Spawn the writer before the listener so if listener creation fails, dropping
        // `tx` exits the writer cleanly without leaking an open listener thread/socket.
        std::thread::Builder::new()
            .name("peerparty-pipe-out".into())
            .spawn(move || writer(out_rx, writer_connected, pending_replace))
            .ok()?;
        std::thread::Builder::new()
            .name("peerparty-pipe-listen".into())
            .spawn(move || listen(in_tx, listen_writer, listen_shutdown))
            .ok()?;
        Some(Pipe {
            endpoint,
            rx,
            tx,
            shutdown,
            wakeup,
            platform: PipePlatformState::new(connected_id),
        })
    }

    /// The variable the game's process finds the endpoint in.
    pub fn env_key(&self) -> &'static str {
        match self.endpoint {
            IpcEndpoint::WinPipe { .. } => peerparty_protocol::env::PIPE,
            IpcEndpoint::TcpToken { .. } => peerparty_protocol::env::IPC,
        }
    }

    /// Enqueues a [`HostMsg`] to be sent to the newest connected hook process.
    pub fn send(&self, msg: &HostMsg) {
        static DROPPED: AtomicU64 = AtomicU64::new(0);
        if let Err(TrySendError::Full(_)) = self.tx.try_send(WriterCmd::Send(msg.to_line())) {
            let n = DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n.is_power_of_two() {
                eprintln!("peerparty: host pipe outbound queue full ({n} dropped)");
            }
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
                map.entry(k.clone()).or_insert_with(|| to_value(v));
            }
            Value::Object(map)
        }
    }
}

/// Write half of a TCP IPC connection. Half-closes the send direction on drop so the
/// hook sees EOF even while `peerparty-pipe-in` still holds the shared `IpcStream`
/// read half.
struct TcpWriteHalf(IpcStream);

impl Write for TcpWriteHalf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl Drop for TcpWriteHalf {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Write);
    }
}

/// Accepts TCP connections one after another; one from off this PC, or that doesn't
/// open with the token, is dropped (`TcpIpcServer::accept`).
fn listen_tcp(
    server: TcpIpcServer,
    tx: SyncSender<HookMsg>,
    writer: PipeWriter,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Acquire) {
        match server.accept() {
            Ok(IpcStreams { read, write }) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                let _ = write.set_write_timeout(Some(TCP_WRITE_TIMEOUT));
                writer.replace(Box::new(TcpWriteHalf(write)));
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
pub(crate) fn reader(stream: impl Read, tx: SyncSender<HookMsg>) {
    static DROPPED: AtomicU64 = AtomicU64::new(0);
    let mut r = BufReader::new(stream);
    let mut line = Vec::new();
    while read_line_capped(&mut r, &mut line, MAX_HOOK_LINE) {
        if let Some(msg) = std::str::from_utf8(&line).ok().and_then(HookMsg::from_line) {
            match tx.try_send(msg) {
                Ok(()) => {
                    HOOK_MSG_SEQ.fetch_add(1, Ordering::Release);
                    peerparty_display::desktop::notify_input();
                }
                Err(TrySendError::Full(_)) => {
                    let n = DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_power_of_two() {
                        eprintln!("peerparty: host pipe inbound queue full ({n} dropped)");
                    }
                }
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
    }
}

fn write_line_vectored_unflushed(out: &mut impl Write, line: &[u8]) -> io::Result<()> {
    let mut written = 0usize;
    let total = line.len() + 1;
    while written < total {
        let res = if let Some(rest) = line.get(written..)
            && !rest.is_empty()
        {
            let bufs = [IoSlice::new(rest), IoSlice::new(b"\n")];
            out.write_vectored(&bufs)
        } else {
            out.write(b"\n")
        };
        match res {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole line",
                ));
            }
            Ok(n) => written += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
fn write_line_vectored(out: &mut impl Write, line: &[u8]) -> io::Result<()> {
    write_line_vectored_unflushed(out, line)?;
    out.flush()
}

fn take_pending_replace(
    pending_replace: &PendingReplace,
    current: &mut Option<(u64, Box<dyn Write + Send>)>,
) {
    if let Some(next) = pending_replace.take() {
        *current = Some(next);
    }
}

fn writer(rx: Receiver<WriterCmd>, connected_id: Arc<AtomicU64>, pending_replace: PendingReplace) {
    let mut current: Option<(u64, Box<dyn Write + Send>)> = None;
    let mut pending: Option<WriterCmd> = None;
    let clear_failed = |current: &mut Option<(u64, Box<dyn Write + Send>)>, failed_id: u64| {
        *current = None;
        let _ = connected_id.compare_exchange(failed_id, 0, Ordering::AcqRel, Ordering::Acquire);
    };
    loop {
        let cmd = match pending.take() {
            Some(c) => c,
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            },
        };
        take_pending_replace(&pending_replace, &mut current);
        let WriterCmd::Send(msg) = cmd else {
            continue;
        };
        let Some((id, out)) = current.as_mut() else {
            continue;
        };
        let active_id = *id;
        if write_line_vectored_unflushed(out, msg.as_bytes()).is_err() {
            clear_failed(&mut current, active_id);
            continue;
        }
        // Coalesce `out.flush()` across back-to-back queued Send commands while
        // preserving 0 ms latency when idle.
        let mut failed = false;
        let mut replaced: Option<(u64, Box<dyn Write + Send>)> = None;
        while let Ok(queued) = rx.try_recv() {
            match queued {
                WriterCmd::Replace => {
                    pending = Some(WriterCmd::Replace);
                    break;
                }
                WriterCmd::Send(more) => {
                    if let Some(next) = pending_replace.take() {
                        replaced = Some(next);
                        pending = Some(WriterCmd::Send(more));
                        break;
                    }
                    if write_line_vectored_unflushed(out, more.as_bytes()).is_err() {
                        failed = true;
                        break;
                    }
                }
            }
        }
        let flush_failed = !failed && out.flush().is_err();
        if failed || flush_failed {
            clear_failed(&mut current, active_id);
        }
        if let Some(next) = replaced {
            current = Some(next);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use peerparty_protocol::ipc::{MAX_HOST_LINE, Notice};
    use peerparty_protocol::transport::TcpIpcClient;
    use std::sync::mpsc::Sender;

    /// The hook's side of one exchange: its messages arrive typed (a state's 64-bit id
    /// exact, a line this build doesn't know skipped), and a command comes back.
    pub(crate) fn exchange(pipe: &Pipe, up: &mut impl Write, down: impl Read) {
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
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while hook_msg_seq() < before_seq + 2 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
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

    #[test]
    fn writer_replace_does_not_block_on_stalled_write_or_clobber_newer_connection() {
        struct BlockingFailWriter {
            entered: Sender<()>,
            release: Receiver<()>,
        }
        impl Write for BlockingFailWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                let _ = self.entered.send(());
                let _ = self.release.recv();
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "stalled peer closed",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct RecordingWriter {
            out: Sender<String>,
        }
        impl Write for RecordingWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let _ = self.out.send(String::from_utf8_lossy(buf).into_owned());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (tx, rx) = mpsc::sync_channel(OUTBOUND_CAP);
        let next_id = Arc::new(AtomicU64::new(0));
        let connected_id = Arc::new(AtomicU64::new(0));
        let pending_replace: PendingReplace = Arc::new(PendingReplaceSlot::new());
        let pw = PipeWriter {
            tx: tx.clone(),
            next_id,
            connected_id: connected_id.clone(),
            pending_replace: pending_replace.clone(),
        };
        let writer_connected = connected_id.clone();
        let handle = std::thread::spawn(move || writer(rx, writer_connected, pending_replace));

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        pw.replace(Box::new(BlockingFailWriter {
            entered: entered_tx,
            release: release_rx,
        }));
        tx.send(WriterCmd::Send("old".into())).unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("writer entered blocking write");

        // Fill the bounded outbound queue completely before calling replace.
        while tx.try_send(WriterCmd::Send("queued".into())).is_ok() {}

        // Replacing the connection while the old write is blocked and the queue is full
        // must return immediately without blocking or deadlocking.
        let (rec_tx, rec_rx) = mpsc::channel();
        pw.replace(Box::new(RecordingWriter { out: rec_tx }));
        let new_id = connected_id.load(Ordering::Acquire);
        assert_eq!(new_id, 2);

        // Unblock the old writer so it returns an error; connected_id must stay at 2,
        // and the replacement writer must receive queued messages without dropping Replace.
        release_tx.send(()).unwrap();
        let received = rec_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("new connection should receive queued message");
        assert_eq!(received, "queued");
        assert_eq!(connected_id.load(Ordering::Acquire), 2);

        drop(pw);
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn write_line_vectored_single_shot() {
        struct CaptureWriter {
            buf: Vec<u8>,
            vectored_calls: usize,
            write_calls: usize,
            flushes: usize,
        }
        impl Write for CaptureWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.write_calls += 1;
                self.buf.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                self.vectored_calls += 1;
                let mut total = 0;
                for b in bufs {
                    self.buf.extend_from_slice(b);
                    total += b.len();
                }
                Ok(total)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }

        let mut w = CaptureWriter {
            buf: Vec::new(),
            vectored_calls: 0,
            write_calls: 0,
            flushes: 0,
        };
        let res = write_line_vectored(&mut w, br#"{"t":"ping"}"#);
        assert!(res.is_ok());
        assert_eq!(w.buf, b"{\"t\":\"ping\"}\n");
        assert_eq!(w.vectored_calls, 1);
        assert_eq!(w.write_calls, 0);
        assert_eq!(w.flushes, 1);
    }

    #[test]
    fn write_line_vectored_partial_writes_across_boundary() {
        struct ChunkedWriter {
            buf: Vec<u8>,
            max_chunk: usize,
            flushes: usize,
        }
        impl Write for ChunkedWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let n = buf.len().min(self.max_chunk);
                self.buf.extend_from_slice(&buf[..n]);
                Ok(n)
            }
            fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                let mut rem = self.max_chunk;
                let mut total = 0;
                for b in bufs {
                    if rem == 0 {
                        break;
                    }
                    let n = b.len().min(rem);
                    self.buf.extend_from_slice(&b[..n]);
                    total += n;
                    rem -= n;
                }
                Ok(total)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }

        let mut w = ChunkedWriter {
            buf: Vec::new(),
            max_chunk: 3,
            flushes: 0,
        };
        let res = write_line_vectored(&mut w, b"abcdefgh");
        assert!(res.is_ok());
        assert_eq!(w.buf, b"abcdefgh\n");
        assert_eq!(w.flushes, 1);

        // Exact line boundary (line.len() written first, newline on second call).
        let mut w2 = ChunkedWriter {
            buf: Vec::new(),
            max_chunk: 5,
            flushes: 0,
        };
        let res2 = write_line_vectored(&mut w2, b"12345");
        assert!(res2.is_ok());
        assert_eq!(w2.buf, b"12345\n");
        assert_eq!(w2.flushes, 1);
    }

    #[test]
    fn write_line_vectored_retries_interrupted() {
        struct InterruptedOnceWriter {
            buf: Vec<u8>,
            calls: usize,
            flushes: usize,
        }
        impl Write for InterruptedOnceWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                if self.calls == 1 {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                self.buf.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                self.calls += 1;
                if self.calls == 1 {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                let mut total = 0;
                for b in bufs {
                    self.buf.extend_from_slice(b);
                    total += b.len();
                }
                Ok(total)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }

        let mut w = InterruptedOnceWriter {
            buf: Vec::new(),
            calls: 0,
            flushes: 0,
        };
        let res = write_line_vectored(&mut w, b"hello");
        assert!(res.is_ok());
        assert_eq!(w.calls, 2);
        assert_eq!(w.buf, b"hello\n");
        assert_eq!(w.flushes, 1);
    }

    #[test]
    fn write_line_vectored_write_zero_error() {
        struct ZeroWriter;
        impl Write for ZeroWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Ok(0)
            }
            fn write_vectored(&mut self, _bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                Ok(0)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut w = ZeroWriter;
        let err = write_line_vectored(&mut w, b"hello");
        assert!(matches!(err, Err(e) if e.kind() == io::ErrorKind::WriteZero));
    }

    #[test]
    fn write_line_vectored_empty_line() {
        let mut buf = Vec::new();
        let res = write_line_vectored(&mut buf, b"");
        assert!(res.is_ok());
        assert_eq!(buf, b"\n");
    }

    #[test]
    fn to_value_keeps_first_duplicate_key() {
        let j = Json::Obj(vec![
            ("dup".to_string(), Json::Int(1)),
            ("other".to_string(), Json::Bool(true)),
            ("dup".to_string(), Json::Int(2)),
        ]);
        let v = to_value(&j);
        assert_eq!(v.get("dup").and_then(serde_json::Value::as_i64), Some(1));
        assert_eq!(
            v.get("other").and_then(serde_json::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn bounded_channels_drop_instead_of_blocking() {
        let (in_tx, in_rx) = mpsc::sync_channel(1);
        let (out_tx, _out_rx) = mpsc::sync_channel::<WriterCmd>(1);
        let pipe = Pipe {
            endpoint: IpcEndpoint::TcpToken {
                addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                token: String::new(),
            },
            rx: in_rx,
            tx: out_tx,
            shutdown: Arc::new(AtomicBool::new(false)),
            wakeup: PipeWakeup::tcp(std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
            platform: PipePlatformState::new(Arc::new(AtomicU64::new(0))),
        };
        // Sending more than capacity must return immediately without blocking.
        pipe.send(&HostMsg::Accept { id: 1 });
        pipe.send(&HostMsg::Accept { id: 2 });

        // Reader must drop excess inbound messages without blocking when queue is full.
        let note = HookMsg::Note(Notice::cant_join("A")).to_line();
        let data = format!("{note}\n{note}\n{note}\n");
        reader(data.as_bytes(), in_tx);
        assert!(pipe.rx.try_recv().is_ok());
        assert!(pipe.rx.try_recv().is_err());
    }
}
