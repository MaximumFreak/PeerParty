//! The connection to the peerparty.exe that started the game, which stays running beside
//! it and draws the overlay (host/src). Each message is one line of JSON, typed
//! in protocol/src/ipc.rs (`HookMsg` up, `HostMsg` down). The host names where it is
//! in `PEERPARTY_IPC` or `PEERPARTY_PIPE` (an `IpcEndpoint`):
//!
//! - Two one-way named pipes, so a read waiting on one never holds up a write on the
//!   other: `<name>-up` carries our messages to the host, `<name>-down` its commands
//!   to us. The pipes' server must be the host whose pid is in the name.
//! - Or a TCP connection on loopback, opened with the host's token: where a named
//!   pipe can't reach (PeerParty outside Wine, the game inside it).
//!
//! Up: `state` (who we are, LAN players, the lobby we're in, invites waiting for the
//! player, settings), sent whenever it changes and every few seconds; `open` (the game
//! asked for an overlay page: its invite dialog, its friends list); `note` (a `Notice`
//! with its code, which the host says in the player's language); `local_saves`.
//!
//! Down: `invite` (one player or everyone), `accept` / `decline` (a waiting invite),
//! `join` (ask a player to invite us), `set` (a setting changed), `overlay` (shown or
//! hidden: games hear it as their SDK's overlay event, and controllers stop reaching
//! the game while it shows), and the rest of `HostMsg`.
//!
//! Without either variable (a game started some other way) none of this runs, and the
//! game calls that would open the overlay do what they did before it existed.

use peerparty_core::sync::traced::Mutex;
use std::io::{BufReader, Read, Write};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use peerparty_core::PeerId;
use peerparty_protocol::env;
use peerparty_protocol::ipc::{
    HookMsg, HostMsg, MAX_HOST_LINE, Notice, msg_type, read_line_capped,
};
use peerparty_protocol::transport::{IpcEndpoint, IpcStream, IpcStreams, TcpIpcClient, host_pid};

use crate::log;
use crate::util::json::Json;

/// Lifecycle phase of the hook-to-host IPC link.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IpcPhase {
    Disconnected = 0,
    Connected = 1,
    HandedOver = 2,
    Shared = 3,
}

impl IpcPhase {
    fn from_u8(v: u8) -> IpcPhase {
        match v {
            1 => IpcPhase::Connected,
            2 => IpcPhase::HandedOver,
            3 => IpcPhase::Shared,
            _ => IpcPhase::Disconnected,
        }
    }
}

/// Maximum number of queued outgoing IPC lines before `send` drops new messages.
const OUT_QUEUE_CAP: usize = 1024;

/// Consolidated runtime state for the host IPC pipe and overlay state caches.
///
/// Lock discipline: `out` (`ipc.out`), `blocked` (`ipc.blocked`), `said` (`ipc.said`),
/// `lan_ip_cache`, and `seen_on_pc` are independent leaf mutexes; never hold more than
/// one at a time, and never perform blocking pipe I/O while holding any of them.
struct IpcState {
    start: Once,
    out: Mutex<Option<SyncSender<String>>>,
    phase: AtomicU8,
    /// Players blocked from the overlay in this run, with their fingerprints (for Undo).
    blocked: Mutex<Vec<(PeerId, String)>>,
    said: Mutex<Vec<&'static str>>,
    lan_ip_cache: Mutex<Option<(Instant, Option<std::net::Ipv4Addr>)>>,
    ports_cache: Mutex<(Option<Instant>, String)>,
    seen_on_pc: Mutex<Vec<(peerparty_core::PeerId, bool)>>,
}

impl IpcState {
    const fn new() -> Self {
        Self {
            start: Once::new(),
            out: Mutex::new("ipc.out", None),
            phase: AtomicU8::new(IpcPhase::Disconnected as u8),
            blocked: Mutex::new("ipc.blocked", Vec::new()),
            said: Mutex::new("ipc.said", Vec::new()),
            lan_ip_cache: Mutex::new("ipc.lan_ip_cache", None),
            ports_cache: Mutex::new("ipc.ports_cache", (None, String::new())),
            seen_on_pc: Mutex::new("ipc.seen_on_pc", Vec::new()),
        }
    }
}

static STATE: IpcState = IpcState::new();

fn phase(order: Ordering) -> IpcPhase {
    IpcPhase::from_u8(STATE.phase.load(order))
}

/// How often the state is checked for changes.
const STATE_EVERY: Duration = Duration::from_millis(250);
/// The state goes out at least this often, so a host that missed one catches up.
const HEARTBEAT: Duration = Duration::from_secs(5);
/// How long the host gets to be there when the game starts.
const FIND_FOR: Duration = Duration::from_secs(10);
/// One TCP connection attempt's wait.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the host is: `PEERPARTY_IPC`, else `PEERPARTY_PIPE` (either may hold any
/// `IpcEndpoint`).
fn endpoint_var() -> Option<String> {
    crate::config::HookConfig::global().process.ipc.clone()
}

/// Whether the host that started the game has the overlay on (it named where it is).
pub fn enabled() -> bool {
    crate::config::HookConfig::global().process.ipc.is_some()
}

/// Whether a host is listening (the overlay can be shown).
pub fn connected() -> bool {
    phase(Ordering::Relaxed) == IpcPhase::Connected
}

/// Starts the connection's threads if the host named where it is.
pub fn start() {
    let Some(spec) = endpoint_var() else { return };
    STATE.start.call_once(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("peerparty-ipc".into())
            .spawn(move || {
                crate::log::enable_async();
                run(&spec);
            })
        {
            crate::log!("ipc: failed to spawn peerparty-ipc thread: {err}");
        }
    });
}

/// This process started the game it was launching (child.rs): let the host go, so
/// the game's own copy of the hook takes the overlay. Our writer ends when its sender
/// goes, closing our end; the host talks to the newest connection.
pub fn hand_over() {
    let mut out = crate::sys::lock(&STATE.out);
    let prev = IpcPhase::from_u8(
        STATE
            .phase
            .swap(IpcPhase::HandedOver as u8, Ordering::AcqRel),
    );
    if prev == IpcPhase::Connected {
        log!("ipc: handing the host over to the game this process started");
    }
    *out = None;
}

/// This bridge/wrapper process spawned the rendered game (`Follow::Share`): stop
/// handling overlay commands here, but keep the `up` channel open so the writer
/// thread continues forwarding live LAN/internet peer state (`bridge: true`) to
/// the host overlay.
pub fn share_with_child() {
    let res = STATE
        .phase
        .try_update(Ordering::AcqRel, Ordering::Acquire, |p| {
            let cur = IpcPhase::from_u8(p);
            matches!(cur, IpcPhase::Disconnected | IpcPhase::Connected)
                .then_some(IpcPhase::Shared as u8)
        });
    if let Ok(prev) = res
        && IpcPhase::from_u8(prev) == IpcPhase::Connected
    {
        log!(
            "ipc: sharing host with the game this bridge started; keeping network state updates live"
        );
    }
}

/// Whether this process has let the host go (or shared it) with a program it started.
pub fn handed_over() -> bool {
    matches!(
        phase(Ordering::Acquire),
        IpcPhase::HandedOver | IpcPhase::Shared
    )
}

/// Whether this process has handed the host completely over to a child it started
/// (`IpcPhase::HandedOver` only; false in `IpcPhase::Shared`, where this process keeps
/// the LAN/ipfwd bridge alive).
pub fn handed_over_exclusively() -> bool {
    phase(Ordering::Acquire) == IpcPhase::HandedOver
}

/// Sends one message to the host (dropped when there's none or the queue is full).
pub fn send(msg: HookMsg) {
    if let Some(tx) = crate::sys::lock(&STATE.out).as_ref() {
        match tx.try_send(msg.to_line()) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                crate::log_throttled!(2, |n| {
                    log!("ipc: outgoing queue full ({OUT_QUEUE_CAP}); dropped message (n={n})");
                });
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {}
        }
    }
}

/// A short message for the player about something they just did (an invite that went,
/// or couldn't): the overlay shows it, or a notification while the overlay is closed.
pub fn note_notice(notice: Notice) {
    if connected() {
        send(HookMsg::Note(notice));
    }
}

/// A game first wrote to one of PeerParty's stand-ins for a service's cloud saves or
/// player data (`service`: "EOS", "PlayFab", ...): said once per service, in the log
/// and as a notice in the overlay (in the player's language), that it stays on this PC
/// in `path`, out of reach of the real service and of other PCs.
pub fn local_store(service: &'static str, path: &std::path::Path) {
    {
        let mut said = crate::sys::lock(&STATE.said);
        if said.contains(&service) {
            return;
        }
        said.push(service);
    }
    let folder = path.parent().unwrap_or(path).display().to_string();
    log!(
        "saves: {service}'s cloud saves and player data are kept on this PC, in {folder}: the real {service} service and other PCs don't see them"
    );
    if connected() {
        send(HookMsg::LocalSaves {
            service: service.into(),
            path: folder,
        });
    }
}

/// Asks the host to show an overlay page. False when there's no host to ask.
pub fn open(page: &str, peer: Option<PeerId>) -> bool {
    if !connected() {
        return false;
    }
    log!("overlay: the game asked for the {page} page");
    send(HookMsg::Open {
        page: page.into(),
        peer: peer.map(|p| p.hex()),
    });
    true
}

fn open_pipe(name: &str, write: bool) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_WRITE_THROUGH keeps small writes from waiting in a buffer.
    std::fs::OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(0x8000_0000)
        .open(name)
        .ok()
}

/// Our end of the connection to write to. A TCP one keeps its port listed as ours
/// (`own::tcp`) while either end of it lives, and says it's done when the writer ends
/// (the read end shares the same socket, so dropping this alone wouldn't).
enum Up {
    Pipe(std::fs::File),
    Tcp {
        stream: IpcStream,
        _held: Arc<peerparty_core::own::Held>,
    },
}

impl Write for Up {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Up::Pipe(f) => f.write(buf),
            Up::Tcp { stream, .. } => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Up::Pipe(f) => f.flush(),
            Up::Tcp { stream, .. } => stream.flush(),
        }
    }
}

impl Drop for Up {
    fn drop(&mut self) {
        if let Up::Tcp { stream, .. } = self {
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    }
}

fn run(spec: &str) {
    match IpcEndpoint::parse(spec) {
        Some(IpcEndpoint::WinPipe { name }) => run_pipes(&name),
        Some(IpcEndpoint::TcpToken { addr, token }) => run_tcp(addr, &token),
        None => log!("ipc: the host's endpoint isn't one PeerParty makes; the overlay is off"),
    }
}

fn run_pipes(base: &str) {
    let deadline = Instant::now() + FIND_FOR;
    let (up, down) = loop {
        if phase(Ordering::Relaxed) == IpcPhase::HandedOver {
            return;
        }
        let up = open_pipe(&format!("{base}-up"), true);
        let down = open_pipe(&format!("{base}-down"), false);
        if let (Some(u), Some(d)) = (up, down) {
            break (u, d);
        }
        if Instant::now() > deadline {
            log!("ipc: no host at {base}; the overlay is off");
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // The pipe's server must be the host the name was made by (its pid is in it):
    // nothing else can stand in for it, even with an instance of the same name.
    let Some(want) = host_pid(base) else {
        log!("ipc: the pipe name {base} carries no host pid; the overlay is off");
        return;
    };
    {
        use std::os::windows::io::AsRawHandle;
        for (side, handle) in [("up", up.as_raw_handle()), ("down", down.as_raw_handle())] {
            let mut got = 0u32;
            // SAFETY: `handle` is an open named pipe handle owned by `up`/`down`, and
            // `got` is a valid stack out-pointer.
            let ok = unsafe {
                windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(
                    handle as _,
                    &mut got,
                )
            } != 0;
            if !ok || got != want {
                log!(
                    "ipc: the {side} pipe {base} is served by process {got}, not the host ({want}); the overlay is off"
                );
                return;
            }
        }
    }
    log!("ipc: connected to the host at {base}");
    serve(Up::Pipe(up), down);
}

fn run_tcp(addr: std::net::SocketAddr, token: &str) {
    let deadline = Instant::now() + FIND_FOR;
    let IpcStreams { read, write } = loop {
        if phase(Ordering::Relaxed) == IpcPhase::HandedOver {
            return;
        }
        match TcpIpcClient::connect(addr, token, CONNECT_TIMEOUT) {
            Ok(s) => break s,
            // The host refused the token: trying again won't change that.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                log!(
                    "ipc: the host on port {} refused us ({e}); the overlay is off",
                    addr.port()
                );
                return;
            }
            Err(e) if Instant::now() > deadline => {
                log!(
                    "ipc: no host on port {} ({e}); the overlay is off",
                    addr.port()
                );
                return;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let Ok(local) = read.local_addr() else { return };
    // Our socket is ours, not the game's: the forwarder never hands a peer to its port.
    let held = Arc::new(peerparty_core::own::tcp(local.port()));
    log!("ipc: connected to the host on port {}", addr.port());
    serve(
        Up::Tcp {
            stream: write,
            _held: held.clone(),
        },
        read,
    );
    drop(held);
}

/// Talks to a connected host until it goes away (or this process hands it over).
fn serve(up: Up, down: impl Read) {
    let (tx, rx) = mpsc::sync_channel::<String>(OUT_QUEUE_CAP);
    {
        let mut out = crate::sys::lock(&STATE.out);
        if phase(Ordering::Acquire) == IpcPhase::HandedOver {
            return;
        }
        *out = Some(tx);
        let _ = STATE.phase.compare_exchange(
            IpcPhase::Disconnected as u8,
            IpcPhase::Connected as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-ipc-out".into())
        .spawn(move || writer(up, rx))
    {
        log!("ipc: could not start writer thread: {e}");
        let _ = STATE.phase.compare_exchange(
            IpcPhase::Connected as u8,
            IpcPhase::Disconnected as u8,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        *crate::sys::lock(&STATE.out) = None;
        return;
    }
    let mut reader = BufReader::new(down);
    let mut line = Vec::new();
    while read_line_capped(&mut reader, &mut line, MAX_HOST_LINE) {
        if matches!(
            phase(Ordering::Acquire),
            IpcPhase::HandedOver | IpcPhase::Shared
        ) {
            return;
        }
        if let Some(msg) = std::str::from_utf8(&line).ok().and_then(Json::parse) {
            match HostMsg::from_json(&msg) {
                Some(cmd) => command(cmd),
                None => log!(
                    "ipc: unknown command {:?}",
                    msg_type(&msg).unwrap_or_default()
                ),
            }
        }
    }
    if matches!(
        phase(Ordering::Acquire),
        IpcPhase::HandedOver | IpcPhase::Shared
    ) {
        return;
    }
    log!("ipc: the host went away");
    let _ = STATE.phase.compare_exchange(
        IpcPhase::Connected as u8,
        IpcPhase::Disconnected as u8,
        Ordering::AcqRel,
        Ordering::Relaxed,
    );
    *crate::sys::lock(&STATE.out) = None;
    crate::overlay::set_visible(false);
    crate::overlay::pads_released();
    crate::window::restore_from_compositor();
}

fn writer(mut up: Up, rx: Receiver<String>) {
    let mut last_state = String::new();
    let mut last_sent: Option<Instant> = None;
    loop {
        let p = phase(Ordering::Acquire);
        if p == IpcPhase::HandedOver {
            return;
        }
        match rx.recv_timeout(STATE_EVERY) {
            Ok(mut msg) => {
                // One pipe write a line, its newline with it.
                msg.push('\n');
                if up.write_all(msg.as_bytes()).is_err() {
                    return;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let bridge = p == IpcPhase::Shared;
        let mut state = std::panic::catch_unwind(|| state_with_role(bridge)).unwrap_or_default();
        if state.is_empty() {
            continue;
        }
        state.push('\n');
        if state == last_state && last_sent.is_some_and(|t| t.elapsed() < HEARTBEAT) {
            continue;
        }
        if up.write_all(state.as_bytes()).is_err() {
            return;
        }
        last_state = state;
        last_sent = Some(Instant::now());
    }
}

const MAX_INVITE_WORKERS: usize = 4;

struct WorkerSlot(&'static AtomicUsize);

impl WorkerSlot {
    fn try_acquire(counter: &'static AtomicUsize, max: usize) -> Option<Self> {
        counter
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(counter))
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn command(cmd: HostMsg) {
    static ACTIVE_INVITE_WORKERS: AtomicUsize = AtomicUsize::new(0);
    match cmd {
        HostMsg::Invite { to } => {
            let Some(slot) = WorkerSlot::try_acquire(&ACTIVE_INVITE_WORKERS, MAX_INVITE_WORKERS)
            else {
                log!(
                    "ipc: dropping invite command; {MAX_INVITE_WORKERS} invite workers already running"
                );
                return;
            };
            let to = to.as_deref().and_then(PeerId::from_hex);
            if let Err(err) = std::thread::Builder::new()
                .name("peerparty-invite".into())
                .spawn(move || {
                    let _slot = slot;
                    crate::invite::to(to);
                })
            {
                log!("ipc: failed to spawn peerparty-invite thread: {err}");
            }
        }
        HostMsg::Accept { id } => {
            crate::invite::accept(id);
        }
        HostMsg::Paste => {
            // Type the clipboard's room code into the game (the overlay is closing).
            crate::invite::type_clipboard();
        }
        HostMsg::Copy { text } => {
            let valid = crate::invite::typing::clean_code(&text).or_else(|| {
                let t = text.trim();
                if let Ok(ip) = t.parse::<std::net::IpAddr>() {
                    return peerparty_core::redact::is_local(ip).then(|| ip.to_string());
                }
                let addr: std::net::SocketAddr = t.parse().ok()?;
                (addr.port() != 0 && peerparty_core::redact::is_local(addr.ip()))
                    .then(|| addr.to_string())
            });
            if let Some(text) = valid {
                crate::invite::typing::set_clipboard(&text);
            }
        }
        HostMsg::Decline { id } => {
            crate::invite::decline(id);
        }
        HostMsg::Join { peer } => {
            if let Some(p) = PeerId::from_hex(&peer)
                && !crate::steam::gs::join_server(p)
            {
                crate::invite::request_join(p);
            }
        }
        HostMsg::Block { peer } => {
            if let Some(p) = PeerId::from_hex(&peer)
                && let Some(lan) = crate::net::lan_if_started()
            {
                match lan.block_peer(p) {
                    Ok(fp) => {
                        log!("ipc: blocked public player {p} ({fp})");
                        let mut b = crate::sys::lock(&STATE.blocked);
                        b.retain(|(q, _)| *q != p);
                        if b.len() >= 16 {
                            b.remove(0);
                        }
                        b.push((p, fp));
                    }
                    Err(e) => log!("ipc: can't block {p}: {e}"),
                }
            }
        }
        // The overlay's voice switches (voice.rs): the microphone, and one player.
        HostMsg::Mic { on } => {
            crate::voice::set_mic(on);
            log!("ipc: microphone {}", if on { "on" } else { "off" });
        }
        HostMsg::Mute { peer, on } => {
            if let Some(p) = PeerId::from_hex(&peer) {
                crate::voice::set_player_muted(p, on);
                log!(
                    "ipc: {p}'s voice {}",
                    if on { "muted" } else { "heard again" }
                );
            }
        }
        // The overlay's Undo, for a player blocked from it in this run.
        HostMsg::Unblock { peer } => {
            if let Some(p) = PeerId::from_hex(&peer)
                && let Some(lan) = crate::net::lan_if_started()
            {
                let fp = crate::sys::lock(&STATE.blocked)
                    .iter()
                    .find(|(q, _)| *q == p)
                    .map(|(_, f)| f.clone());
                match fp.map(|fp| lan.unblock(&fp)) {
                    Some(Ok(_)) => {
                        crate::sys::lock(&STATE.blocked).retain(|(q, _)| *q != p);
                        log!("ipc: unblocked public player {p}");
                    }
                    Some(Err(e)) => log!("ipc: can't unblock {p}: {e}"),
                    None => log!("ipc: can't unblock {p}: not blocked in this run"),
                }
            }
        }
        HostMsg::Set { key, value } => {
            if key == "internet" {
                set_internet(&value);
            } else {
                crate::config::settings::set(&key, &value);
            }
        }
        HostMsg::Overlay {
            visible,
            why,
            pads_held,
        } => {
            if let Some(why) = why.filter(|_| visible && !crate::overlay::visible()) {
                log!("overlay: opened by {why}");
            }
            crate::overlay::set_visible_holding(visible, pads_held);
        }
        // The buttons down when the overlay closed are up.
        HostMsg::PadsHeld { on } => {
            if !on {
                crate::overlay::pads_released();
            }
        }
        HostMsg::Hotkeys { vks } => crate::input::set_overlay_hotkeys(&vks),
        HostMsg::Note { text } => {
            // A line from the overlay host for the game's log.
            log!("{}", text.chars().take(300).collect::<String>());
        }
        HostMsg::Frame { name } => crate::overlay::frame_ready(&name),
        HostMsg::Instance(spec) => {
            let has_pane = spec.pane.is_some();
            crate::window::update_spec(spec);
            if has_pane {
                crate::video::ensure_viewport_hooks();
            }
        }
        HostMsg::InputShm { name } => {
            crate::input::attach_shm(&name);
        }
        HostMsg::Capture {
            enabled,
            ring,
            event,
            pace,
            pixels,
        } => {
            crate::video::set_capture(
                enabled,
                ring.as_deref(),
                event.as_deref(),
                pace.as_deref(),
                pixels,
            );
        }
        HostMsg::DevicesChanged => {
            // What the hook knows of devices first, so the game's own look finds it fresh.
            let change = crate::input::devices_changed();
            crate::window::notify_devices_changed(&change);
        }
        HostMsg::WinInput(ev) => {
            crate::window::post_forwarded_input(ev);
        }
    }
}

/// The overlay's internet switch: the room and public sessions on or off, live. Off
/// keeps LAN players; it takes a moment (sessions say goodbye), so not on the pipe's thread.
fn set_internet(value: &str) {
    struct InternetQueue {
        running: bool,
        pending: Option<bool>,
    }

    struct InternetWorkerGuard {
        armed: bool,
    }

    impl InternetWorkerGuard {
        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for InternetWorkerGuard {
        fn drop(&mut self) {
            if self.armed {
                crate::sys::lock(&INTERNET_QUEUE).running = false;
            }
        }
    }

    static INTERNET_QUEUE: Mutex<InternetQueue> = Mutex::new(
        "ipc.internet_queue",
        InternetQueue {
            running: false,
            pending: None,
        },
    );
    let on = env::parse_bool(value) != Some(false);
    let Some(lan) = crate::net::lan_if_started() else {
        // Not started yet: it starts that way.
        peerparty_core::choose_internet(on);
        log!(
            "ipc: internet play will start {}",
            if on { "on" } else { "off" }
        );
        return;
    };
    peerparty_core::choose_internet(on);
    {
        let mut q = crate::sys::lock(&INTERNET_QUEUE);
        q.pending = Some(on);
        if q.running {
            log!(
                "ipc: internet worker already running; queued latest state ({})",
                if on { "on" } else { "off" }
            );
            return;
        }
        q.running = true;
    }
    let mut guard = InternetWorkerGuard { armed: true };
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-internet".into())
        .spawn(move || {
            loop {
                let on = {
                    let mut q = crate::sys::lock(&INTERNET_QUEUE);
                    match q.pending.take() {
                        Some(on) => on,
                        None => {
                            q.running = false;
                            guard.disarm();
                            return;
                        }
                    }
                };
                if lan.set_internet(on) {
                    log!(
                        "ipc: internet play switched {}",
                        if on { "on" } else { "off" }
                    );
                }
            }
        })
    {
        log!("ipc: failed to spawn peerparty-internet thread: {err}");
    }
}

#[path = "ipc_state.rs"]
mod ipc_state;

pub(crate) use ipc_state::on_this_pc;
use ipc_state::state_with_role;
#[cfg(test)]
use ipc_state::{
    detect_foreign_overlays, probe_foreign_overlays, seen_on_pc_cached, steam_overlay_env_active,
};

#[cfg(test)]
#[path = "ipc_tests.rs"]
mod tests;
