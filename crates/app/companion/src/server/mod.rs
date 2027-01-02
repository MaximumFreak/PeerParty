//! Multithreaded single-port HTTP/HTTPS + WebSocket Companion Screen streaming server.
//!
//! - Auto-multiplexes plain HTTP/WS and RFC 8446 TLS 1.3 HTTPS/WSS on one TCP port by
//!   peeking byte 0 (`0x16` = TLS ClientHello).
//! - Registers its `TcpListener` with `peerparty_base::own::tcp` so PeerParty's typed-IP
//!   forwarder never treats our Companion server socket as a game socket.

mod encoder;
mod session;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use peerparty_base::own;
use peerparty_base::sync::{Condvar, Mutex};

/// Coalesced event-driven wakeup primitive for the active companion session writer loop.
///
/// Pairs a generation counter under a `Mutex` with a `Condvar` so producers
/// (`ReaderMailbox` pushes, rumble updates, `set_source`, `disconnect_client`, and stop)
/// cannot lose a wakeup between the writer's check and `wait_timeout`.
pub(super) struct SessionWake {
    seq: Mutex<u64>,
    cv: Condvar,
}

impl SessionWake {
    pub(super) const fn new() -> Self {
        Self {
            seq: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    pub(super) fn snapshot(&self) -> u64 {
        *self.seq.lock()
    }

    pub(super) fn notify(&self) {
        let mut g = self.seq.lock();
        *g = g.wrapping_add(1);
        self.cv.notify_all();
    }

    pub(super) fn wait_since(&self, seen: u64, timeout: Duration) -> bool {
        if timeout.is_zero() {
            return *self.seq.lock() != seen;
        }
        let g = self.seq.lock();
        if *g != seen {
            return true;
        }
        let (ng, res) = self.cv.wait_timeout(g, timeout);
        *ng != seen || !res.timed_out()
    }
}

const MAX_CONCURRENT_CONNS: usize = 16;
const MAX_EVENTS: usize = 64;
/// Callback invoked for diagnostic companion server notes.
pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

use crate::capture::CompanionSource;
use crate::config::{ActiveCodec, CompanionConfig, CompanionStatus, DEFAULT_PORT, QualityPreset};
use crate::encoder::probe_hardware_encoder_name;
use crate::http::{self, HttpRequest};
use crate::input::CompanionInputState;
use crate::net::discover_lan_ipv4s;
use crate::tls::{MaybeTlsStream, SelfSignedIdentity, TlsServerStream};
use crate::web;

/// Events emitted by the Companion Screen server back to `SessionHost` so the virtual
/// monitor bounds, refresh rate, and UI refresh immediately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompanionEvent {
    /// A companion device paired and reported its viewport dimensions & refresh rate.
    Connected {
        /// Friendly device name.
        device: String,
        /// Clamped virtual display width.
        width: u32,
        /// Clamped virtual display height.
        height: u32,
        /// Negotiated refresh rate in Hz.
        refresh_hz: u32,
    },
    /// The connected companion rotated or resized its viewport.
    Resized {
        /// New virtual display width.
        width: u32,
        /// New virtual display height.
        height: u32,
        /// Updated refresh rate in Hz.
        refresh_hz: u32,
    },
    /// The companion device disconnected.
    Disconnected,
}

pub(super) struct AuthFailureState {
    pub(super) count: u32,
    pub(super) blocked_until: Option<Instant>,
    pub(super) last_seen: Instant,
}

pub(super) struct SharedState {
    pub(super) config: CompanionConfig,
    pub(super) status: CompanionStatus,
    pub(super) source: Option<CompanionSource>,
    pub(super) source_rev: u64,
    pub(super) events: Vec<CompanionEvent>,
    pub(super) disconnect_gen: u64,
    pub(super) active_sock: Option<TcpStream>,
    pub(super) auth_failures: HashMap<IpAddr, AuthFailureState>,
    pub(super) logger: Option<LogFn>,
}

impl SharedState {
    pub(super) fn push_event(&mut self, event: CompanionEvent) {
        push_event_into(&mut self.events, event);
    }
}

fn push_event_into(events: &mut Vec<CompanionEvent>, event: CompanionEvent) {
    if let CompanionEvent::Resized {
        width,
        height,
        refresh_hz,
    } = event
        && let Some(CompanionEvent::Resized {
            width: prev_w,
            height: prev_h,
            refresh_hz: prev_hz,
        }) = events.last_mut()
    {
        *prev_w = width;
        *prev_h = height;
        *prev_hz = refresh_hz;
        return;
    }
    if events.len() >= MAX_EVENTS {
        let overflow = events.len() - (MAX_EVENTS - 1);
        events.drain(..overflow);
    }
    events.push(event);
}

#[derive(Clone)]
pub(super) struct SessionCtx {
    pub(super) stop: Arc<AtomicBool>,
    pub(super) connected: Arc<AtomicBool>,
    pub(super) shared: Arc<Mutex<SharedState>>,
    pub(super) shared_rev: Arc<AtomicU64>,
    pub(super) input: Arc<CompanionInputState>,
    pub(super) active_session: Arc<Mutex<()>>,
    pub(super) source_ack: Arc<AtomicU64>,
    pub(super) source_ack_cv: Arc<Condvar>,
    pub(super) session_wake: Arc<SessionWake>,
}

/// Running Companion Screen streaming server owned by `SessionHost`.
pub struct CompanionServer {
    port: u16,
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    shared_rev: Arc<AtomicU64>,
    input: Arc<CompanionInputState>,
    active_session: Arc<Mutex<()>>,
    source_ack: Arc<AtomicU64>,
    source_ack_cv: Arc<Condvar>,
    session_wake: Arc<SessionWake>,
    listener_thread: Option<JoinHandle<()>>,
    _own_tcp: Option<own::Held>,
}

impl CompanionServer {
    /// Starts the Companion Screen server on `config.port` (or `DEFAULT_PORT`, falling back
    /// to an OS-assigned ephemeral port if occupied).
    pub fn start(config: CompanionConfig) -> std::io::Result<Self> {
        let listener = bind_listener(config.port)?;
        let port = listener.local_addr()?.port();
        let own_tcp = own::tcp(port);

        let lan_ips = discover_lan_ipv4s();
        let primary_ip = lan_ips
            .first()
            .copied()
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST);
        let identity = Arc::new(SelfSignedIdentity::generate(&lan_ips));

        let http_url = format!("http://{primary_ip}:{port}/#t={}", config.token);
        let https_url = format!("https://{primary_ip}:{port}/#t={}", config.token);
        let hw_probe = probe_hardware_encoder_name().unwrap_or("Adaptive Tiles");

        let status = CompanionStatus {
            active: true,
            port,
            http_url,
            https_url,
            prefer_https: config.prefer_https,
            pin: config.pin.clone(),
            preset: config.preset,
            input_enabled: config.input_enabled,
            connected: false,
            device_name: String::new(),
            viewport: config.default_size,
            refresh_hz: config.default_refresh_hz,
            codec: ActiveCodec::Idle,
            encoder_name: hw_probe.to_string(),
            client_renderer: String::new(),
            has_remote_gamepad: false,
            telemetry: Default::default(),
        };

        let input = Arc::new(CompanionInputState::new(config.input_enabled));
        let stop = Arc::new(AtomicBool::new(false));
        let connected = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(SharedState {
            config,
            status,
            source: None,
            source_rev: 0,
            events: Vec::new(),
            disconnect_gen: 0,
            active_sock: None,
            auth_failures: HashMap::new(),
            logger: None,
        }));
        let shared_rev = Arc::new(AtomicU64::new(0));
        let active_session = Arc::new(Mutex::new(()));
        let source_ack = Arc::new(AtomicU64::new(0));
        let source_ack_cv = Arc::new(Condvar::new());
        let session_wake = Arc::new(SessionWake::new());

        let r_wake = Arc::clone(&session_wake);
        input.set_rumble_wake(Some(Arc::new(move || r_wake.notify())));

        let ctx = SessionCtx {
            stop: Arc::clone(&stop),
            connected: Arc::clone(&connected),
            shared: Arc::clone(&shared),
            shared_rev: Arc::clone(&shared_rev),
            input: Arc::clone(&input),
            active_session: Arc::clone(&active_session),
            source_ack: Arc::clone(&source_ack),
            source_ack_cv: Arc::clone(&source_ack_cv),
            session_wake: Arc::clone(&session_wake),
        };
        let listener_thread = thread::Builder::new()
            .name("peerparty-companion".into())
            .spawn(move || {
                accept_loop(listener, identity, ctx);
            })?;

        Ok(Self {
            port,
            stop,
            connected,
            shared,
            shared_rev,
            input,
            active_session,
            source_ack,
            source_ack_cv,
            session_wake,
            listener_thread: Some(listener_thread),
            _own_tcp: Some(own_tcp),
        })
    }

    /// Returns a live snapshot of the server's pairing URLs, device status, and telemetry.
    pub fn status(&self) -> CompanionStatus {
        let mut st = self.shared.lock().status.clone();
        st.has_remote_gamepad = self.input.has_remote_gamepad();
        st
    }

    /// Returns whether a companion device is currently connected without locking `shared`
    /// or cloning the full [`CompanionStatus`] payload (avoids `String` clones and the
    /// extra input lock on the 2 Hz telemetry refresh tick).
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    /// Returns a handle to the thread-safe remote input bridge for `SessionHost`.
    pub fn input_state(&self) -> Arc<CompanionInputState> {
        Arc::clone(&self.input)
    }

    /// Drains all pending [`CompanionEvent`]s since the previous tick.
    pub fn drain_events(&self) -> Vec<CompanionEvent> {
        let mut g = self.shared.lock();
        std::mem::take(&mut g.events)
    }

    /// Updates the game frame source streamed to the Companion Screen.
    ///
    /// When clearing the source (`None`) while a client is streaming, waits briefly for the
    /// active session thread to acknowledge releasing its `FrameTap` ring so Monitor 0 can
    /// safely take ownership without racing on `FLAG_COMPOSITOR_LIVE` or `stop_reading()`.
    pub fn set_source(&self, source: Option<CompanionSource>) {
        let is_clear = source.is_none();
        let (rev, connected) = {
            let mut g = self.shared.lock();
            g.source = source;
            g.source_rev = g.source_rev.wrapping_add(1);
            self.shared_rev.fetch_add(1, Ordering::Release);
            (g.source_rev, g.status.connected)
        };
        self.session_wake.notify();
        if is_clear && connected {
            let deadline = Instant::now() + Duration::from_millis(200);
            let mut g = self.shared.lock();
            while self.source_ack.load(Ordering::Acquire) != rev && g.status.connected {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (ng, res) = self.source_ack_cv.wait_timeout(g, rem);
                g = ng;
                if res.timed_out() {
                    break;
                }
            }
        }
    }

    /// Toggles whether the QR code displays `https://` (WebGPU/WebCodecs/Gamepad) or `http://`.
    pub fn set_prefer_https(&self, prefer_https: bool) {
        let mut g = self.shared.lock();
        g.config.prefer_https = prefer_https;
        g.status.prefer_https = prefer_https;
    }

    /// Updates the streaming latency/quality preset live.
    pub fn set_preset(&self, preset: QualityPreset) {
        let mut g = self.shared.lock();
        g.config.preset = preset;
        g.status.preset = preset;
        self.shared_rev.fetch_add(1, Ordering::Release);
        drop(g);
        self.session_wake.notify();
    }

    /// Enables or disables remote companion input forwarding into `InputHub`.
    pub fn set_input_enabled(&self, enabled: bool) {
        self.input.set_enabled(enabled);
        let mut g = self.shared.lock();
        g.config.input_enabled = enabled;
        g.status.input_enabled = enabled;
        self.shared_rev.fetch_add(1, Ordering::Release);
        drop(g);
        self.session_wake.notify();
    }

    /// Registers an optional wakeup callback fired whenever remote Companion input arrives
    /// so the session host wakes immediately without waiting for the next polling tick.
    pub fn set_input_wake(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.input.set_wake(wake);
    }

    /// Registers an optional diagnostic logger callback for TLS/HTTP handshake errors.
    pub fn set_logger(&self, logger: Option<LogFn>) {
        self.shared.lock().logger = logger;
    }

    /// Disconnects any currently connected companion client cleanly.
    pub fn disconnect_client(&self) {
        self.input.clear_all();
        let old_sock = {
            let mut g = self.shared.lock();
            g.disconnect_gen = g.disconnect_gen.wrapping_add(1);
            self.shared_rev.fetch_add(1, Ordering::Release);
            g.active_sock.take()
        };
        self.session_wake.notify();
        if let Some(s) = old_sock {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for CompanionServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.session_wake.notify();
        self.disconnect_client();
        self.input.set_rumble_wake(None);
        // Self-connect wakes the blocking `TcpListener::accept()` immediately.
        let wake_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port).into();
        let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(100));
        if let Some(h) = self.listener_thread.take() {
            let _ = h.join();
        }
        // Wait for any active streaming session to release its `FrameTap` ring before returning.
        drop(self.active_session.lock());
    }
}

fn bind_listener(requested_port: u16) -> std::io::Result<TcpListener> {
    if requested_port != 0 {
        return TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, requested_port));
    }
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT))
        .or_else(|_| TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))
}

struct ConnSlotGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for ConnSlotGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

fn log_shared(shared: &Arc<Mutex<SharedState>>, msg: &str) {
    let cb = shared.lock().logger.clone();
    if let Some(f) = cb {
        f(msg);
    }
}

fn accept_loop(listener: TcpListener, identity: Arc<SelfSignedIdentity>, ctx: SessionCtx) {
    let active_conns = Arc::new(AtomicUsize::new(0));
    while !ctx.stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                if ctx.stop.load(Ordering::Acquire) {
                    drop(stream);
                    break;
                }
                // Enforce a strict concurrency cap so a LAN flood cannot exhaust OS threads.
                let prev = active_conns.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_CONCURRENT_CONNS {
                    active_conns.fetch_sub(1, Ordering::AcqRel);
                    drop(stream);
                    continue;
                }
                let guard = ConnSlotGuard {
                    active: Arc::clone(&active_conns),
                };
                let id = Arc::clone(&identity);
                let conn_ctx = ctx.clone();
                let _ = thread::Builder::new()
                    .name("peerparty-companion-conn".into())
                    .spawn(move || {
                        let _slot = guard;
                        handle_connection(stream, id, conn_ctx);
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(250));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn handle_connection(stream: TcpStream, identity: Arc<SelfSignedIdentity>, ctx: SessionCtx) {
    let peer_ip = stream.peer_addr().ok().map(|a| a.ip());
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(http::HEADER_TIMEOUT));
    let _ = stream.set_write_timeout(Some(http::HEADER_TIMEOUT));

    let mut peek = [0u8; 1];
    if stream.peek(&mut peek).ok() != Some(1) {
        return;
    }
    let mut conn = if peek[0] == 0x16 {
        match TlsServerStream::accept_with_deadline(
            stream,
            &identity,
            crate::tls::HANDSHAKE_TIMEOUT,
            |s, rem| {
                let _ = s.set_read_timeout(Some(rem));
            },
        ) {
            Ok(tls) => MaybeTlsStream::Tls(Box::new(tls)),
            Err(e) => {
                log_shared(
                    &ctx.shared,
                    &format!("companion: TLS handshake failed: {e}"),
                );
                return;
            }
        }
    } else {
        MaybeTlsStream::Plain(stream)
    };

    let (req, leftover) = match http::read_request_buffered_with_deadline(
        &mut conn,
        http::HEADER_TIMEOUT,
        |c, rem| {
            let _ = c.get_ref().set_read_timeout(Some(rem));
        },
    ) {
        Ok(r) => r,
        Err(e) => {
            log_shared(&ctx.shared, &format!("companion: HTTP read failed: {e}"));
            return;
        }
    };

    if req.path == "/ws" && req.is_ws_upgrade() {
        let Some(ws_key) = req.header("sec-websocket-key") else {
            return;
        };
        if http::write_ws_upgrade(&mut conn, ws_key).is_err() {
            return;
        }
        session::run_ws_session(conn, leftover, peer_ip, ctx);
    } else {
        serve_http_asset(&mut conn, &req, &ctx.shared);
    }
}

fn serve_http_asset(
    conn: &mut MaybeTlsStream<TcpStream>,
    req: &HttpRequest,
    shared: &Arc<Mutex<SharedState>>,
) {
    match req.path.as_str() {
        "/" | "/index.html" => {
            let (body, is_gz) = web::index_html(req.accepts_gzip());
            let _ = http::write_response(conn, "200 OK", "text/html; charset=utf-8", body, is_gz);
        }
        "/manifest.webmanifest" => {
            let _ = http::write_response(
                conn,
                "200 OK",
                "application/manifest+json; charset=utf-8",
                web::MANIFEST_JSON.as_bytes(),
                false,
            );
        }
        "/api/info" => {
            let g = shared.lock();
            let info = serde_json::json!({
                "name": "PeerParty Companion Screen",
                "game_title": g.config.game_title,
                "connected": g.status.connected,
                "tls": conn.is_tls(),
            });
            let body = serde_json::to_vec(&info).unwrap_or_default();
            let _ = http::write_response(
                conn,
                "200 OK",
                "application/json; charset=utf-8",
                &body,
                false,
            );
        }
        _ => {
            let _ = http::write_response(
                conn,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"Not Found",
                false,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn serves_embedded_web_client_over_http_and_pairs_over_ws() {
        let cfg = CompanionConfig {
            port: 0,
            game_title: "Test Co-op".into(),
            ..Default::default()
        };
        let token = cfg.token.clone();
        let srv = CompanionServer::start(cfg).expect("start server");
        let port = srv.status().port;
        assert!(port > 0);

        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect http");
        s.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .expect("write get");
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).expect("read http");
        let text = String::from_utf8_lossy(&resp);
        assert!(text.starts_with("HTTP/1.1 200 OK"));
        assert!(text.contains("PeerParty Companion Screen"));

        let mut ws_sock = TcpStream::connect(("127.0.0.1", port)).expect("connect ws");
        ws_sock
            .write_all(
                b"GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .expect("write upgrade");
        let mut hdr_buf = [0u8; 256];
        let n = ws_sock.read(&mut hdr_buf).expect("read 101");
        assert!(String::from_utf8_lossy(&hdr_buf[..n]).contains("101 Switching Protocols"));

        let hello = serde_json::json!({
            "token": token,
            "device": "UnitTest iPad",
            "width": 1920,
            "height": 1080,
            "refresh_hz": 60,
            "renderer": "WebGPU + CAS"
        });
        let mut payload = vec![crate::protocol::MSG_HELLO];
        payload.extend_from_slice(&serde_json::to_vec(&hello).expect("json"));
        write_masked_client_ws(&mut ws_sock, &payload);

        let mut pad = vec![crate::protocol::MSG_INPUT_PAD];
        pad.extend_from_slice(&0x1000u32.to_le_bytes());
        pad.extend_from_slice(&[200, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        write_masked_client_ws(&mut ws_sock, &pad);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if srv.status().connected && srv.input_state().snapshot().pad.buttons == 0x1000 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let st = srv.status();
        assert!(st.connected);
        assert_eq!(st.device_name, "UnitTest iPad");
        assert_eq!(st.viewport, (1920, 1080));
        assert_eq!(srv.input_state().snapshot().pad.buttons, 0x1000);
        let events = srv.drain_events();
        assert!(events.iter().any(|e| matches!(
            e,
            CompanionEvent::Connected {
                width: 1920,
                height: 1080,
                ..
            }
        )));
    }

    #[test]
    fn session_wake_wakes_immediately_and_coalesces_early_notify() {
        let wake = Arc::new(SessionWake::new());

        // Pre-wait notification must not be lost.
        let seen = wake.snapshot();
        wake.notify();
        let t0 = Instant::now();
        assert!(wake.wait_since(seen, Duration::from_secs(2)));
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "expected immediate return after pre-wait notify"
        );

        // Mid-wait notification must wake well before the timeout.
        let seen = wake.snapshot();
        let w = Arc::clone(&wake);
        let notifier = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            w.notify();
        });
        let t1 = Instant::now();
        assert!(wake.wait_since(seen, Duration::from_secs(2)));
        notifier.join().expect("join notifier");
        assert!(
            t1.elapsed() < Duration::from_millis(500),
            "expected prompt wakeup from notify, took {:?}",
            t1.elapsed()
        );

        // Timeout with no notification must return false.
        let seen = wake.snapshot();
        assert!(!wake.wait_since(seen, Duration::from_millis(10)));
    }

    #[test]
    fn drop_shuts_down_idle_listener_promptly() {
        let cfg = CompanionConfig {
            port: 0,
            game_title: "Shutdown Test".into(),
            ..Default::default()
        };
        let srv = CompanionServer::start(cfg).expect("start server");
        assert!(srv.status().port > 0);
        let t0 = Instant::now();
        drop(srv);
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "idle server drop took too long: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn set_source_clear_acks_promptly_while_connected() {
        let cfg = CompanionConfig {
            port: 0,
            game_title: "SourceAck Test".into(),
            ..Default::default()
        };
        let token = cfg.token.clone();
        let srv = CompanionServer::start(cfg).expect("start server");
        let port = srv.status().port;

        let mut ws_sock = TcpStream::connect(("127.0.0.1", port)).expect("connect ws");
        ws_sock
            .write_all(
                b"GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .expect("write upgrade");
        let mut hdr_buf = [0u8; 256];
        let n = ws_sock.read(&mut hdr_buf).expect("read 101");
        assert!(String::from_utf8_lossy(&hdr_buf[..n]).contains("101 Switching Protocols"));

        let hello = serde_json::json!({
            "token": token,
            "device": "AckTest Device",
            "width": 1280,
            "height": 720,
            "refresh_hz": 60,
            "renderer": "WebGPU"
        });
        let mut payload = vec![crate::protocol::MSG_HELLO];
        payload.extend_from_slice(&serde_json::to_vec(&hello).expect("json"));
        write_masked_client_ws(&mut ws_sock, &payload);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !srv.is_connected() {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(srv.is_connected());

        let t0 = Instant::now();
        srv.set_source(None);
        assert!(
            t0.elapsed() < Duration::from_millis(150),
            "set_source(None) waited too long: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn is_connected_reflects_atomic_mirror_without_locking_shared() {
        let cfg = CompanionConfig {
            port: 0,
            game_title: "IsConnected Test".into(),
            ..Default::default()
        };
        let srv = CompanionServer::start(cfg).expect("start server");
        assert!(!srv.is_connected());
        srv.connected.store(true, Ordering::Release);
        assert!(srv.is_connected());
        // Verify lock-free read does not depend on `shared`.
        let _held = srv.shared.lock();
        assert!(srv.is_connected());
        srv.connected.store(false, Ordering::Release);
        assert!(!srv.is_connected());
    }

    #[test]
    fn push_event_coalesces_consecutive_resizes_and_caps_queue() {
        let mut events = Vec::new();
        push_event_into(
            &mut events,
            CompanionEvent::Resized {
                width: 1280,
                height: 720,
                refresh_hz: 60,
            },
        );
        push_event_into(
            &mut events,
            CompanionEvent::Resized {
                width: 1920,
                height: 1080,
                refresh_hz: 120,
            },
        );
        assert_eq!(
            events,
            vec![CompanionEvent::Resized {
                width: 1920,
                height: 1080,
                refresh_hz: 120,
            }]
        );

        push_event_into(&mut events, CompanionEvent::Disconnected);
        push_event_into(
            &mut events,
            CompanionEvent::Resized {
                width: 800,
                height: 600,
                refresh_hz: 60,
            },
        );
        assert_eq!(events.len(), 3);

        let mut capped = Vec::new();
        for i in 0..(MAX_EVENTS + 10) {
            let ev = if i % 2 == 0 {
                CompanionEvent::Disconnected
            } else {
                CompanionEvent::Connected {
                    device: format!("d{i}"),
                    width: 1280,
                    height: 720,
                    refresh_hz: 60,
                }
            };
            push_event_into(&mut capped, ev);
        }
        assert_eq!(capped.len(), MAX_EVENTS);
        assert_eq!(capped.first(), Some(&CompanionEvent::Disconnected));
    }

    fn write_masked_client_ws(s: &mut TcpStream, payload: &[u8]) {
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x82);
        if payload.len() <= 125 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        s.write_all(&frame).expect("write ws");
        s.flush().expect("flush ws");
    }
}
