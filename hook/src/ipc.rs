//! The connection to the peerparty.exe that started the game, which stays running beside
//! it and draws the overlay (launcher/src/host). Each message is one line of JSON, typed
//! in protocol/src/ipc.rs (`HookMsg` up, `HostMsg` down). The launcher names where it is
//! in `PEERPARTY_IPC` or `PEERPARTY_PIPE` (an `IpcEndpoint`):
//!
//! - Two one-way named pipes, so a read waiting on one never holds up a write on the
//!   other: `<name>-up` carries our messages to the launcher, `<name>-down` its commands
//!   to us. The pipes' server must be the launcher whose pid is in the name.
//! - Or a TCP connection on loopback, opened with the launcher's token: where a named
//!   pipe can't reach (a launcher outside Wine, the game inside it).
//!
//! Up: `state` (who we are, LAN players, the lobby we're in, invites waiting for the
//! player, settings), sent whenever it changes and every few seconds; `open` (the game
//! asked for an overlay page: its invite dialog, its friends list); `note` (a `Notice`
//! with its code, which the launcher says in the player's language); `local_saves`.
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
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use peerparty_core::PeerId;
use peerparty_protocol::env;
use peerparty_protocol::ipc::{
    HookMsg, HostMsg, MAX_HOST_LINE, Notice, msg_type, read_line_capped,
};
use peerparty_protocol::transport::{IpcEndpoint, IpcStreams, TcpIpcClient, launcher_pid};

use crate::log;
use crate::util::json::Json;

/// Lifecycle phase of the hook-to-launcher IPC link.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum IpcPhase {
    Disconnected = 0,
    Connected = 1,
    HandedOver = 2,
}

impl IpcPhase {
    fn from_u8(v: u8) -> IpcPhase {
        match v {
            1 => IpcPhase::Connected,
            2 => IpcPhase::HandedOver,
            _ => IpcPhase::Disconnected,
        }
    }
}

/// Consolidated runtime state for the launcher IPC pipe and overlay state caches.
///
/// Lock discipline: `out` (`ipc.out`), `blocked` (`ipc.blocked`), `said` (`ipc.said`),
/// `lan_ip_cache`, and `seen_on_pc` are independent leaf mutexes; never hold more than
/// one at a time, and never perform blocking pipe I/O while holding any of them.
struct IpcState {
    start: Once,
    out: Mutex<Option<Sender<String>>>,
    phase: AtomicU8,
    /// Players blocked from the overlay in this run, with their fingerprints (for Undo).
    blocked: Mutex<Vec<(PeerId, String)>>,
    said: Mutex<Vec<&'static str>>,
    lan_ip_cache: Mutex<Option<(Instant, Option<std::net::Ipv4Addr>)>>,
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
/// The state goes out at least this often, so a launcher that missed one catches up.
const HEARTBEAT: Duration = Duration::from_secs(5);
/// How long the launcher gets to be there when the game starts.
const FIND_FOR: Duration = Duration::from_secs(10);
/// One TCP connection attempt's wait.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the launcher is: `PEERPARTY_IPC`, else `PEERPARTY_PIPE` (either may hold any
/// `IpcEndpoint`).
fn endpoint_var() -> Option<String> {
    crate::config::HookConfig::global().process.ipc.clone()
}

/// Whether the launcher that started the game has the overlay on (it named where it is).
pub fn enabled() -> bool {
    endpoint_var().is_some()
}

/// Whether a launcher is listening (the overlay can be shown).
pub fn connected() -> bool {
    phase(Ordering::Relaxed) == IpcPhase::Connected
}

/// Starts the connection's threads if the launcher named where it is.
pub fn start() {
    let Some(spec) = endpoint_var() else { return };
    STATE.start.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("peerparty-ipc".into())
            .spawn(move || {
                crate::log::enable_async();
                run(&spec);
            });
    });
}

/// This process started the game it was launching (child.rs): let the launcher go, so
/// the game's own copy of the hook takes the overlay. Our writer ends when its sender
/// goes, closing our end; the launcher talks to the newest connection.
pub fn hand_over() {
    let mut out = crate::sys::lock(&STATE.out);
    let prev = IpcPhase::from_u8(
        STATE
            .phase
            .swap(IpcPhase::HandedOver as u8, Ordering::AcqRel),
    );
    if prev == IpcPhase::Connected {
        log!("ipc: handing the launcher over to the game this process started");
    }
    *out = None;
}

/// Whether this process has let the launcher go to a program it started.
pub fn handed_over() -> bool {
    phase(Ordering::Relaxed) == IpcPhase::HandedOver
}

/// Sends one message to the launcher (dropped when there's none).
pub fn send(msg: HookMsg) {
    if let Some(tx) = crate::sys::lock(&STATE.out).as_ref() {
        let _ = tx.send(msg.to_line());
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

/// Asks the launcher to show an overlay page. False when there's no launcher to ask.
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
/// (the read end is a second handle on the same socket, so dropping this alone wouldn't).
enum Up {
    Pipe(std::fs::File),
    Tcp {
        stream: std::net::TcpStream,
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
        None => log!("ipc: the launcher's endpoint isn't one PeerParty makes; the overlay is off"),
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
            log!("ipc: no launcher at {base}; the overlay is off");
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // The pipe's server must be the launcher the name was made by (its pid is in it):
    // nothing else can stand in for it, even with an instance of the same name.
    let Some(want) = launcher_pid(base) else {
        log!("ipc: the pipe name {base} carries no launcher pid; the overlay is off");
        return;
    };
    {
        use std::os::windows::io::AsRawHandle;
        for (side, handle) in [("up", up.as_raw_handle()), ("down", down.as_raw_handle())] {
            let mut got = 0u32;
            let ok = unsafe {
                windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(
                    handle as _,
                    &mut got,
                )
            } != 0;
            if !ok || got != want {
                log!(
                    "ipc: the {side} pipe {base} is served by process {got}, not the launcher ({want}); the overlay is off"
                );
                return;
            }
        }
    }
    log!("ipc: connected to the launcher at {base}");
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
            // The launcher refused the token: trying again won't change that.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                log!(
                    "ipc: the launcher on port {} refused us ({e}); the overlay is off",
                    addr.port()
                );
                return;
            }
            Err(e) if Instant::now() > deadline => {
                log!(
                    "ipc: no launcher on port {} ({e}); the overlay is off",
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
    log!("ipc: connected to the launcher on port {}", addr.port());
    serve(
        Up::Tcp {
            stream: write,
            _held: held.clone(),
        },
        read,
    );
    drop(held);
}

/// Talks to a connected launcher until it goes away (or this process hands it over).
fn serve(up: Up, down: impl Read) {
    let (tx, rx) = mpsc::channel::<String>();
    {
        let mut out = crate::sys::lock(&STATE.out);
        if phase(Ordering::Acquire) == IpcPhase::HandedOver {
            return;
        }
        *out = Some(tx);
        STATE
            .phase
            .store(IpcPhase::Connected as u8, Ordering::Release);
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
        if phase(Ordering::Relaxed) == IpcPhase::HandedOver {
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
    if phase(Ordering::Relaxed) == IpcPhase::HandedOver {
        return;
    }
    log!("ipc: the launcher went away");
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
        if phase(Ordering::Acquire) == IpcPhase::HandedOver {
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
        let mut state = std::panic::catch_unwind(state).unwrap_or_default();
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

fn peer_of(hex: &str) -> Option<PeerId> {
    PeerId::from_hex(hex)
}

fn command(cmd: HostMsg) {
    match cmd {
        HostMsg::Invite { to } => {
            let to = to.as_deref().and_then(peer_of);
            std::thread::spawn(move || crate::invite::to(to));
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
                let ip: std::net::IpAddr = t.parse().ok()?;
                peerparty_core::inet::redact::is_local(ip).then(|| ip.to_string())
            });
            if let Some(text) = valid {
                crate::invite::typing::set_clipboard(&text);
            }
        }
        HostMsg::Decline { id } => {
            crate::invite::decline(id);
        }
        HostMsg::Join { peer } => {
            if let Some(p) = peer_of(&peer)
                && !crate::steam::gs::join_server(p)
            {
                crate::invite::request_join(p);
            }
        }
        HostMsg::Block { peer } => {
            if let Some(p) = peer_of(&peer)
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
            if let Some(p) = peer_of(&peer) {
                crate::voice::set_player_muted(p, on);
                log!(
                    "ipc: {p}'s voice {}",
                    if on { "muted" } else { "heard again" }
                );
            }
        }
        // The overlay's Undo, for a player blocked from it in this run.
        HostMsg::Unblock { peer } => {
            if let Some(p) = peer_of(&peer)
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
    let _ = std::thread::Builder::new()
        .name("peerparty-internet".into())
        .spawn(move || {
            if lan.set_internet(on) {
                log!(
                    "ipc: internet play switched {}",
                    if on { "on" } else { "off" }
                );
            }
        });
}

/// Other stores' overlays loaded in the game: their hotkeys stay theirs.
///
/// Steam's `steamclient` loads `GameOverlayRenderer` during `SteamAPI_Init` even when
/// the game wasn't started from Steam (so `GameOverlayUI` isn't attached and Shift+Tab
/// opens nothing). `SteamOverlayGameId` is only set when Steam started the game with
/// its overlay. Split-screen copies sit behind PeerParty's compositor window, where no
/// store overlay opens on its hotkey either.
fn foreign_overlays() -> Vec<&'static str> {
    // Split-screen copies never yield hotkeys to store overlays; return before any
    // `GetModuleHandleW` probe so the IPC writer thread never blocks on the PEB loader
    // lock while the game is inside a slow `LoadLibrary` during startup.
    if crate::window::focus_spoofed() {
        return Vec::new();
    }
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let steam_env = steam_overlay_env_active(std::env::var_os("SteamOverlayGameId").as_deref());
    probe_foreign_overlays(false, steam_env, |n| {
        let w: Vec<u16> = n.encode_utf16().chain(Some(0)).collect();
        !unsafe { GetModuleHandleW(w.as_ptr()) }.is_null()
    })
}

fn probe_foreign_overlays(
    split_screen: bool,
    steam_overlay_env: bool,
    mut is_loaded: impl FnMut(&str) -> bool,
) -> Vec<&'static str> {
    if split_screen {
        return Vec::new();
    }
    let steam = steam_overlay_env
        && (is_loaded("GameOverlayRenderer64.dll") || is_loaded("GameOverlayRenderer.dll"));
    let epic = is_loaded("EOSOVH-Win64-Shipping.dll") || is_loaded("EOSOVH-Win32-Shipping.dll");
    let ea = is_loaded("igo64.dll") || is_loaded("igo32.dll");
    detect_foreign_overlays(false, steam_overlay_env, steam, epic, ea)
}

fn steam_overlay_env_active(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_some_and(|v| !v.is_empty() && v != "0")
}

fn detect_foreign_overlays(
    split_screen: bool,
    steam_overlay_env: bool,
    steam_dll: bool,
    epic_dll: bool,
    ea_dll: bool,
) -> Vec<&'static str> {
    if split_screen {
        return Vec::new();
    }
    let mut out = Vec::new();
    if steam_overlay_env && steam_dll {
        out.push("steam");
    }
    if epic_dll {
        out.push("epic");
    }
    if ea_dll {
        out.push("ea");
    }
    out
}

/// This PC's primary private LAN IPv4 address (never a public internet address), cached
/// briefly so `state()` doesn't re-enumerate adapters every second.
fn own_lan_ip() -> Option<std::net::Ipv4Addr> {
    let now = Instant::now();
    if let Some((at, ip)) = *crate::sys::lock(&STATE.lan_ip_cache)
        && now.saturating_duration_since(at) < Duration::from_secs(10)
    {
        return ip;
    }
    let addrs = peerparty_core::local_ipv4();
    let picked = addrs
        .iter()
        .copied()
        .find(|ip| ip.is_private())
        .or_else(|| {
            addrs.into_iter().find(|ip| {
                !ip.is_loopback()
                    && !ip.is_unspecified()
                    && !ip.is_link_local()
                    && peerparty_core::inet::redact::is_local(std::net::IpAddr::V4(*ip))
            })
        });
    *crate::sys::lock(&STATE.lan_ip_cache) = Some((now, picked));
    picked
}

/// What the overlay shows, as one line of JSON.
fn state() -> String {
    let mut fields: Vec<(&str, Json)> = Vec::new();
    fields.push(("pid", Json::u64(u64::from(std::process::id()))));
    fields.push((
        "lan",
        Json::Bool(crate::net::enabled() && !crate::net::official_servers()),
    ));
    fields.push((
        "official_servers",
        Json::Bool(crate::net::official_servers()),
    ));
    let sdks: Vec<Json> = crate::net::fronts()
        .iter()
        .map(|f| Json::str(f.name()))
        .collect();
    fields.push(("sdks", Json::Arr(sdks)));
    // Whether the game joins by room code (Photon): the overlay offers to copy and paste codes.
    fields.push(("codes", Json::Bool(crate::photon::in_use())));
    fields.push(("can_invite", Json::Bool(crate::invite::can_invite())));
    // Why there's nothing to invite to: its English, and its code and arguments for the
    // launcher to say in the player's language.
    let why_not = crate::invite::why_not();
    fields.push((
        "invite_note",
        Json::str(why_not.as_ref().map(|b| b.english()).unwrap_or_default()),
    ));
    fields.push((
        "invite_block",
        why_not.as_ref().map_or(Json::Null, |b| b.to_json()),
    ));
    // Layers the player turned off that this game needs: the overlay says what each costs.
    let off: Vec<Json> = crate::net::off_layers()
        .into_iter()
        .map(Json::str)
        .collect();
    fields.push(("layers_off", Json::Arr(off)));
    let foreign: Vec<Json> = foreign_overlays().into_iter().map(Json::str).collect();
    fields.push(("foreign", Json::Arr(foreign)));
    fields.push(("present", Json::str(crate::video::api())));
    // Whether the overlay should draw inside the game's frames from the start (asked
    // to, or `auto` in Gamescope), and what the game runs under when it isn't Windows.
    fields.push(("prefer_ingame", Json::Bool(crate::video::prefer_ingame())));
    fields.push(("wine", crate::sys::wine::to_json()));
    fields.push((
        "settings",
        Json::obj(vec![(
            "auto_accept",
            Json::Bool(crate::config::settings::auto_accept()),
        )]),
    ));
    let lan = crate::net::lan_if_started();
    // The overlay's internet switch: whether it's on, and whether there's anything
    // (a room code or public sessions) for it to switch.
    fields.push((
        "internet_on",
        Json::Bool(lan.map_or_else(peerparty_core::internet_wanted, |l| l.internet_on())),
    ));
    fields.push((
        "internet_configured",
        Json::Bool(
            lan.map_or_else(crate::net::ipfwd::internet_configured, |l| {
                l.internet_configured()
            }),
        ),
    ));
    let vlan_on = crate::net::vlan::active();
    let name_of = |p: PeerId| {
        lan.and_then(|l| l.peer_name(p))
            .unwrap_or_else(|| format!("Player {}", &p.hex()[..6]))
    };
    if let Some(l) = lan {
        // Which of this PC's player slots this copy holds (0: the first player).
        let slot = if l.server() || l.slot() == u32::MAX {
            0
        } else {
            l.slot()
        };
        let me_ip = crate::net::vlan::own_virtual_ip()
            .or_else(own_lan_ip)
            .map(|ip| ip.to_string())
            .unwrap_or_default();
        // In virtual LAN mode, `me_ip` (`10.240/12`) already routes for local, LAN and
        // internet peers alike. In single-copy mode, internet friends reach us at our
        // `198.18/15` stand-in instead of our real IP.
        let me_stand_in = if !vlan_on && l.internet_configured() && l.internet_on() {
            peerparty_core::fwd::Forwarder::address_of(l.me()).to_string()
        } else {
            String::new()
        };
        fields.push((
            "me",
            Json::obj(vec![
                ("id", Json::str(l.me().hex())),
                ("name", Json::str(l.name())),
                ("slot", Json::u64(u64::from(slot))),
                ("ip", Json::str(me_ip)),
                ("stand_in", Json::str(me_stand_in)),
            ]),
        ));
    } else if let Some((slot, peer_id, vip)) = crate::net::vlan::own_slot_info() {
        fields.push((
            "me",
            Json::obj(vec![
                ("id", Json::str(peer_id.hex())),
                ("name", Json::str(format!("Player {}", slot + 1))),
                ("slot", Json::u64(u64::from(slot))),
                ("ip", Json::str(vip.to_string())),
            ]),
        ));
    } else if let Some(lip) = own_lan_ip() {
        fields.push(("me", Json::obj(vec![("ip", Json::str(lip.to_string()))])));
    }
    let here = crate::invite::current_lobby();
    if let Some(lobby) = &here {
        let members: Vec<Json> = lobby
            .members
            .iter()
            .map(|m| {
                Json::obj(vec![
                    ("id", Json::str(m.id.hex())),
                    (
                        "name",
                        Json::str(if lan.is_some_and(|l| l.me() == m.id) {
                            lan.map(|l| l.name().to_string()).unwrap_or_default()
                        } else {
                            name_of(m.id)
                        }),
                    ),
                    ("owner", Json::Bool(m.id == lobby.owner)),
                ])
            })
            .collect();
        fields.push((
            "lobby",
            Json::obj(vec![
                ("id", Json::str(lobby.id.clone())),
                ("kind", Json::str(lobby.namespace.clone())),
                ("max", Json::u64(u64::from(lobby.max_members))),
                ("members", Json::Arr(members)),
            ]),
        ));
    }
    let peers: Vec<Json> = if let Some(l) = lan {
        l.peers()
            .into_iter()
            .filter(|(p, _)| !crate::net::has_live_host(*p))
            .map(|(p, name)| {
                // In our lobby, or with us in a session whose lobbies don't say so
                // (demonware/mm.rs `together`).
                let with_me = here.as_ref().is_some_and(|h| h.member(p).is_some())
                    || crate::invite::in_our_session(p);
                let presence = l.presence(p);
                let status = presence
                    .iter()
                    .find(|(k, _)| k == "steam_display" || k == "status")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                // The overlay may show a LAN peer's virtual LAN or private address,
                // nothing else: internet peers (rooms, public players) never have their
                // real address on screen (they get a synthetic typed-IP address below).
                let trust = l.peer_trust(p);
                let ip = if trust == Some(peerparty_core::Trust::Lan) {
                    if vlan_on {
                        peerparty_core::fwd::Forwarder::vlan_address_of(p).to_string()
                    } else {
                        l.peer_direct_ip(p)
                            .filter(|ip| peerparty_core::inet::redact::is_local(*ip))
                            .map(|ip| ip.to_string())
                            .unwrap_or_default()
                    }
                } else {
                    String::new()
                };
                let via = match trust {
                    Some(peerparty_core::Trust::Public) => "public",
                    Some(peerparty_core::Trust::Room) => "room",
                    _ => "lan",
                };
                let fp = l.peer_key(p).unwrap_or_default();
                // A dedicated server goes by the name it advertises, if it has one.
                let server = crate::net::is_server_peer(p);
                let this_pc = on_this_pc(p);
                let name = presence
                    .iter()
                    .find(|(k, v)| {
                        server && k == crate::net::SERVER_NAME_KEY && !v.trim().is_empty()
                    })
                    .map_or(name, |(_, v)| v.clone());
                Json::obj(vec![
                    ("id", Json::str(p.hex())),
                    ("name", Json::str(name)),
                    ("server", Json::Bool(server)),
                    ("this_pc", Json::Bool(this_pc)),
                    ("with_me", Json::Bool(with_me)),
                    ("status", Json::str(status)),
                    ("ip", Json::str(ip)),
                    ("via", Json::str(via)),
                    ("fp", Json::str(fp)),
                    ("same_build", Json::Bool(crate::net::same_build(p))),
                    ("muted", Json::Bool(crate::voice::player_muted(p))),
                ])
            })
            .collect()
    } else if vlan_on {
        // Official Servers split-screen (or before an SDK starts `Lan`): show the other
        // local copies on the virtual LAN board with their routable `10.240/12` IPs.
        crate::net::vlan::local_peers_snapshot()
            .into_iter()
            .map(|(slot, pid, vip)| {
                Json::obj(vec![
                    ("id", Json::str(pid.hex())),
                    ("name", Json::str(format!("Player {}", slot + 1))),
                    ("server", Json::Bool(false)),
                    ("this_pc", Json::Bool(true)),
                    ("with_me", Json::Bool(false)),
                    ("status", Json::str("")),
                    ("ip", Json::str(vip.to_string())),
                    ("via", Json::str("lan")),
                    ("fp", Json::str("")),
                    ("same_build", Json::Bool(true)),
                    ("muted", Json::Bool(false)),
                ])
            })
            .collect()
    } else {
        Vec::new()
    };
    fields.push(("peers", Json::Arr(peers)));
    fields.push((
        "voice",
        Json::obj(vec![
            ("in_use", Json::Bool(crate::voice::in_use())),
            ("mic", Json::Bool(crate::voice::mic_on())),
        ]),
    ));
    // The overlay's Internet page: how internet play is doing, with no addresses (the
    // status keeps them out already; ports and counts only).
    let mut internet = Vec::new();
    if let Some(l) = lan {
        for (mode, st) in [("room", l.internet_status()), ("public", l.public_status())] {
            let Some(st) = st else { continue };
            let peers: Vec<Json> =
                st.peers
                    .iter()
                    .filter(|p| p.connected)
                    .map(|p| {
                        Json::obj(vec![
                            (
                                "name",
                                Json::str(p.id.map(name_of).unwrap_or_else(|| p.name.clone())),
                            ),
                            (
                                "rtt_ms",
                                Json::int(p.rtt.map_or(-1, |r| {
                                    i64::try_from(r.as_millis()).unwrap_or(i64::MAX)
                                })),
                            ),
                            ("bridged", Json::Bool(p.bridged)),
                            ("resent", Json::u64(p.resent)),
                            ("ipv6", Json::Bool(p.ipv6)),
                            // What to type in a game that asks for an IP (ipfwd.rs): a
                            // synthetic virtual LAN (`10.240/12`) or stand-in (`198.18/15`)
                            // address, never the player's real address.
                            (
                                "address",
                                Json::str(
                                    p.id.map(|id| {
                                        if vlan_on {
                                            peerparty_core::fwd::Forwarder::vlan_address_of(id)
                                                .to_string()
                                        } else {
                                            peerparty_core::fwd::Forwarder::address_of(id)
                                                .to_string()
                                        }
                                    })
                                    .unwrap_or_default(),
                                ),
                            ),
                        ])
                    })
                    .collect();
            internet.push(Json::obj(vec![
                ("mode", Json::str(mode)),
                ("room", Json::str(st.room.clone())),
                ("online", Json::Bool(st.public.is_some())),
                ("nat", Json::str(st.nat.describe())),
                (
                    "port_map",
                    Json::str(st.port_map.clone().unwrap_or_default()),
                ),
                ("dht_nodes", Json::u64(st.dht_nodes as u64)),
                ("found", Json::u64(st.candidates as u64)),
                ("blocked", Json::u64(st.blocked as u64)),
                ("peers", Json::Arr(peers)),
            ]));
        }
    }
    fields.push(("internet", Json::Arr(internet)));
    // Players on our network we hear but can't connect to (their firewall, most often):
    // the overlay says so, and points at the fix on their PC.
    // Only while the engine runs: the overlay checks the firewall then.
    if let Some(l) = lan {
        fields.push(("lan_unreachable", Json::u64(l.unreachable().len() as u64)));
        // Players of this game on another PeerParty: they can't connect, and the overlay
        // says why (and who should update).
        let other = l.other_versions();
        fields.push(("lan_other_version", Json::u64(other.len() as u64)));
        fields.push((
            "lan_newer_version",
            Json::Bool(other.iter().any(|newer| *newer)),
        ));
    }
    let pending: Vec<Json> = crate::invite::pending()
        .into_iter()
        .map(|p| {
            Json::obj(vec![
                // Exact: an id past 2^53 would come back as another through an f64.
                ("id", Json::u64(p.id)),
                ("from", Json::str(p.from.hex())),
                ("name", Json::str(name_of(p.from))),
                ("kind", Json::str(p.kind())),
                ("code", Json::str(p.code().unwrap_or_default())),
            ])
        })
        .collect();
    fields.push(("pending", Json::Arr(pending)));
    HookMsg::State(Json::obj(fields)).to_line()
}

/// Whether a peer is another copy on this PC (its id is one of this PC's identity
/// slots'): the player's own second copy or server, not someone else. Looked up once
/// per peer: a copy's key file is written before it meets anyone.
pub(crate) fn on_this_pc(peer: peerparty_core::PeerId) -> bool {
    if crate::net::vlan::vlan_ip_for_peer(peer).is_some() {
        return true;
    }
    let mut seen = crate::sys::lock(&STATE.seen_on_pc);
    if let Some((_, here)) = seen.iter().find(|(p, _)| *p == peer) {
        return *here;
    }
    let dir = peerparty_core::Identity::default_dir();
    let here = peerparty_core::Identity::ids_on_this_pc(&dir).contains(&peer);
    if seen.len() > 256 {
        seen.clear();
    }
    seen.push((peer, here));
    here
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_pid_comes_from_the_pipe_name() {
        assert_eq!(
            launcher_pid(r"\\.\pipe\peerparty-4242-0011aabbccddeeff"),
            Some(4242)
        );
        assert_eq!(launcher_pid(r"\\.\pipe\something-else"), None);
        let mut r = std::io::Cursor::new(b"{\"t\":\"note\"}\nxxxxxxxxxx\n".to_vec());
        let mut line = Vec::new();
        assert!(read_line_capped(&mut r, &mut line, 16));
        assert_eq!(line, b"{\"t\":\"note\"}");
        assert!(!read_line_capped(&mut r, &mut line, 4));
    }

    /// Over TCP: the hook proves the token, its socket's port is ours (the forwarder
    /// won't deliver to it) until both of its ends are gone, and the writer's end says
    /// so to the launcher.
    #[test]
    fn a_tcp_connection_is_held_as_ours_while_it_lives() {
        use peerparty_protocol::transport::TcpIpcServer;
        use std::io::BufRead;
        use std::sync::Barrier;
        let token = "00112233445566778899aabbccddeeff";
        let server = TcpIpcServer::bind(token).unwrap();
        let addr = server.local_addr().unwrap();
        let ready = Arc::new(Barrier::new(2));
        let ready_server = Arc::clone(&ready);
        let launcher = std::thread::spawn(move || {
            ready_server.wait();
            let IpcStreams { read, .. } = server.accept().unwrap();
            read.set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut r = BufReader::new(read);
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            assert_eq!(HookMsg::from_line(line.trim_end()), Some(HookMsg::Close));
            // The hook's writer ended: the launcher reads the end.
            line.clear();
            assert_eq!(r.read_line(&mut line).unwrap(), 0);
        });
        ready.wait();
        let IpcStreams { read, write } =
            TcpIpcClient::connect(addr, token, Duration::from_secs(10)).unwrap();
        let port = read.local_addr().unwrap().port();
        let held = Arc::new(peerparty_core::own::tcp(port));
        let mut up = Up::Tcp {
            stream: write,
            _held: held.clone(),
        };
        assert!(peerparty_core::own::is_held(true, port));
        up.write_all(format!("{}\n", HookMsg::Close.to_line()).as_bytes())
            .unwrap();
        drop(held);
        assert!(
            peerparty_core::own::is_held(true, port),
            "the writer's end still lives"
        );
        drop(up);
        assert!(!peerparty_core::own::is_held(true, port));
        launcher.join().unwrap();
        drop(read);
    }

    /// What the launcher sends comes in typed, ids exact.
    #[test]
    fn commands_are_typed() {
        assert_eq!(
            HostMsg::from_line(r#"{"t":"accept","id":18446744073709551615}"#),
            Some(HostMsg::Accept { id: u64::MAX })
        );
        assert_eq!(
            HostMsg::from_line(r#"{"t":"mute","peer":"00aa","on":true}"#),
            Some(HostMsg::Mute {
                peer: "00aa".into(),
                on: true
            })
        );
        assert_eq!(peer_of("not hex"), None);
    }

    /// Steam's overlay DLL loaded without Steam's overlay env (a game started outside
    /// Steam) isn't an active overlay, and split screen never yields keys to one.
    #[test]
    fn foreign_overlays_need_an_active_overlay() {
        assert_eq!(
            detect_foreign_overlays(false, false, true, false, false),
            Vec::<&str>::new()
        );
        assert_eq!(
            detect_foreign_overlays(false, true, true, false, false),
            vec!["steam"]
        );
        assert_eq!(
            detect_foreign_overlays(false, false, true, true, true),
            vec!["epic", "ea"]
        );
        assert_eq!(
            detect_foreign_overlays(true, true, true, true, true),
            Vec::<&str>::new()
        );
        assert!(!steam_overlay_env_active(None));
        assert!(!steam_overlay_env_active(Some(std::ffi::OsStr::new(""))));
        assert!(!steam_overlay_env_active(Some(std::ffi::OsStr::new("0"))));
        assert!(steam_overlay_env_active(Some(std::ffi::OsStr::new(
            "48000"
        ))));
    }

    /// Split-screen skips all overlay DLL probes (avoiding the PEB loader lock), and
    /// Steam's overlay DLLs are only probed when `SteamOverlayGameId` is active.
    #[test]
    fn foreign_overlay_probes_short_circuit() {
        let mut probed = Vec::new();
        assert_eq!(
            probe_foreign_overlays(true, true, |dll| {
                probed.push(dll.to_string());
                true
            }),
            Vec::<&str>::new()
        );
        assert!(probed.is_empty());

        probed.clear();
        assert_eq!(
            probe_foreign_overlays(false, false, |dll| {
                probed.push(dll.to_string());
                false
            }),
            Vec::<&str>::new()
        );
        assert!(
            !probed
                .iter()
                .any(|dll| dll.starts_with("GameOverlayRenderer"))
        );
        assert_eq!(probed.len(), 4);

        probed.clear();
        assert_eq!(
            probe_foreign_overlays(false, true, |dll| {
                probed.push(dll.to_string());
                dll == "GameOverlayRenderer64.dll"
            }),
            vec!["steam"]
        );
        assert!(probed.iter().any(|dll| dll == "GameOverlayRenderer64.dll"));
        assert!(!probed.iter().any(|dll| dll == "GameOverlayRenderer.dll"));
    }
}
