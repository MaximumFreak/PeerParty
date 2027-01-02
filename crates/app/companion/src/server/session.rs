//! Active WebSocket streaming session loop with split blocking reader & writer threads.
//!
//! Splitting the TCP / TLS 1.3 stream right after authentication guarantees that:
//! - Incoming TLS records and WebSocket frames are read to completion with zero read-timeout
//!   truncation or cipher desync.
//! - Remote gamepad / mouse / keyboard packets apply immediately without waiting on video
//!   encoding, and immediately wake PeerParty's `InputHub`.
//! - The video capture/encode/write loop paces frames smoothly without blocking on socket reads.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use peerparty_base::sync::{Condvar, Mutex};

use crate::abr::{AbrController, TelemetryInput};
use crate::capture::{CompanionSource, FrameTap};
use crate::config::{ActiveCodec, QualityPreset, clamp_companion_viewport};
use crate::input::{CompanionInputState, MouseInput, PadInput};
use crate::protocol::{
    ClientHello, ClientMsg, ClientResize, MAX_CLIENT_MSG_BYTES, ServerStateMsg, VideoPacketHeader,
    decode_client_msg, encode_pong, encode_rumble, encode_server_state, encode_video_header,
};
use crate::tls::{MaybeTlsStream, MaybeTlsWriter, constant_time_eq};
use crate::ws;

use super::encoder::SessionEncoder;
use super::{CompanionEvent, SessionCtx, SessionWake, SharedState};

/// Maximum wait while a capture source is attached and the ABR frame slot is already open
/// (balances smooth video capture latency against CPU wakeups when a game is paused).
const ACTIVE_SOURCE_POLL_INTERVAL: Duration = Duration::from_millis(4);
/// Periodic telemetry/status snapshot interval and max sleep for idle/no-source sessions.
const STATUS_PUSH_INTERVAL: Duration = Duration::from_millis(250);

/// Scales the active-ready capture poll interval to a quarter of the target frame period
/// (clamped to `1..=4 ms`) so high-Hz sessions avoid multi-millisecond wake jitter without
/// adding idle wakeups when no source is attached.
fn active_source_poll_interval(cur_hz: u32) -> Duration {
    if cur_hz == 0 {
        return ACTIVE_SOURCE_POLL_INTERVAL;
    }
    let quarter_period_us = 1_000_000u64 / (u64::from(cur_hz) * 4);
    Duration::from_micros(quarter_period_us)
        .clamp(Duration::from_millis(1), ACTIVE_SOURCE_POLL_INTERVAL)
}

fn poll_interval_with_backoff(base: Duration, misses: u32) -> Duration {
    if misses >= 128 {
        base.max(Duration::from_millis(50))
    } else if misses >= 64 {
        base.max(Duration::from_millis(33))
    } else if misses >= 32 {
        base.max(Duration::from_millis(12))
    } else if misses >= 16 {
        base.max(Duration::from_millis(8))
    } else {
        base
    }
}

fn update_miss_count(misses: &mut u32, emitted_bytes: usize) {
    if emitted_bytes > 0 {
        *misses = 0;
    } else {
        *misses = misses.saturating_add(1);
    }
}

/// Write-time threshold above which we proactively signal ABR send backpressure so bitrate
/// steps down before TCP congestion ever hits the hard socket write timeout.
const WRITE_BACKPRESSURE_THRESHOLD: Duration = Duration::from_millis(120);

struct TelemetrySample {
    rtt_us: u32,
    jitter_us: u32,
    decode_us: u32,
    render_us: u32,
    fps_x10: u16,
    dropped: u16,
    decode_queue: u8,
    rx_kbps: u32,
}

struct WsPong {
    data: [u8; 125],
    len: u8,
}

impl WsPong {
    fn from_slice(src: &[u8]) -> Self {
        let len = src.len().min(125);
        let mut data = [0u8; 125];
        if let (Some(dst), Some(s)) = (data.get_mut(..len), src.get(..len)) {
            dst.copy_from_slice(s);
        }
        Self {
            data,
            len: len as u8,
        }
    }

    fn as_slice(&self) -> &[u8] {
        self.data.get(..usize::from(self.len)).unwrap_or(&[])
    }
}

#[derive(Default)]
struct ReaderMailbox {
    pongs: Vec<(u64, u64)>,
    ws_pongs: Vec<WsPong>,
    telemetry: Vec<TelemetrySample>,
    pli_requested: bool,
    resizes: Vec<ClientResize>,
}

impl ReaderMailbox {
    fn clear(&mut self) {
        self.pongs.clear();
        self.ws_pongs.clear();
        self.telemetry.clear();
        self.pli_requested = false;
        self.resizes.clear();
    }
}

struct SessionLoopState {
    my_gen: u64,
    game_title: String,
    https_url: String,
    input_enabled: bool,
    cur_w: u32,
    cur_h: u32,
    cur_hz: u32,
    last_preset: QualityPreset,
    last_shared_rev: u64,
    last_source_rev: u64,
    cached_source: Option<CompanionSource>,
    tap_misses: u32,
    seq: u32,
    start_epoch: Instant,
    last_status_push: Instant,
    abr: AbrController,
    tap: FrameTap,
    enc: SessionEncoder,
    drained_mailbox: ReaderMailbox,
    encode_packets: Vec<(u8, u8, Vec<u8>)>,
}

const MAX_AUTH_FAILURE_ENTRIES: usize = 256;
const AUTH_FAILURE_TTL: Duration = Duration::from_secs(60);

fn authenticate(
    shared: &Arc<Mutex<SharedState>>,
    peer_ip: Option<IpAddr>,
    candidate: &str,
) -> bool {
    let mut g = shared.lock();
    let now = Instant::now();
    if let Some(ip) = peer_ip
        && let Some(entry) = g.auth_failures.get(&ip)
        && let Some(until) = entry.blocked_until
        && now < until
    {
        return false;
    }
    let trimmed = candidate.trim();
    let ok = constant_time_eq(trimmed.as_bytes(), g.config.token.as_bytes())
        || constant_time_eq(
            trimmed.to_ascii_uppercase().as_bytes(),
            g.config.pin.as_bytes(),
        );
    if let Some(ip) = peer_ip {
        if ok {
            g.auth_failures.remove(&ip);
        } else {
            let entry = if let Some(entry) = g.auth_failures.get_mut(&ip) {
                entry
            } else {
                if g.auth_failures.len() >= MAX_AUTH_FAILURE_ENTRIES {
                    g.auth_failures.retain(|_, st| {
                        st.blocked_until.is_some_and(|u| now < u)
                            || now.saturating_duration_since(st.last_seen) < AUTH_FAILURE_TTL
                    });
                    if g.auth_failures.len() >= MAX_AUTH_FAILURE_ENTRIES
                        && let Some(oldest_ip) = g
                            .auth_failures
                            .iter()
                            .min_by_key(|(_, st)| st.last_seen)
                            .map(|(k, _)| *k)
                    {
                        g.auth_failures.remove(&oldest_ip);
                    }
                }
                g.auth_failures
                    .entry(ip)
                    .or_insert_with(|| super::AuthFailureState {
                        count: 0,
                        blocked_until: None,
                        last_seen: now,
                    })
            };
            if let Some(until) = entry.blocked_until
                && now >= until
            {
                entry.count = 0;
                entry.blocked_until = None;
            }
            entry.last_seen = now;
            entry.count = entry.count.saturating_add(1);
            if entry.count >= 5 {
                entry.blocked_until = Some(now + Duration::from_secs(5));
            }
        }
    }
    ok
}

const HELLO_TIMEOUT: Duration = Duration::from_secs(4);

fn read_initial_hello(
    conn: &mut MaybeTlsStream<TcpStream>,
    leftover: &mut Vec<u8>,
) -> Option<ClientHello> {
    let _ = conn.get_ref().set_read_timeout(Some(HELLO_TIMEOUT));
    let mut br = io::BufReader::new(io::Cursor::new(std::mem::take(leftover)).chain(&mut *conn));
    let frame = ws::read_frame_with_deadline(
        &mut br,
        MAX_CLIENT_MSG_BYTES,
        HELLO_TIMEOUT,
        |r, rem| {
            let _ = r
                .get_ref()
                .get_ref()
                .1
                .get_ref()
                .set_read_timeout(Some(rem));
        },
        |_| {},
    );
    let buffered = br.buffer().to_vec();
    let (cursor, _) = br.into_inner().into_inner();
    let pos = cursor.position() as usize;
    let prev_leftover = cursor.into_inner();
    leftover.extend_from_slice(&buffered);
    if let Some(tail) = prev_leftover.get(pos..) {
        leftover.extend_from_slice(tail);
    }
    match frame {
        Ok(Some(frame)) if frame.opcode == ws::OP_BINARY => match decode_client_msg(&frame.payload)
        {
            Some(ClientMsg::Hello(h)) => Some(h),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn run_ws_session(
    mut conn: MaybeTlsStream<TcpStream>,
    mut leftover: Vec<u8>,
    peer_ip: Option<IpAddr>,
    ctx: SessionCtx,
) {
    let SessionCtx {
        stop,
        connected,
        shared,
        shared_rev,
        input,
        active_session,
        source_ack,
        source_ack_cv,
        session_wake,
    } = ctx;
    let Some(hello) = read_initial_hello(&mut conn, &mut leftover) else {
        return;
    };
    if !authenticate(&shared, peer_ip, &hello.token) {
        let _ = ws::write_frame(&mut conn, ws::OP_CLOSE, &4001u16.to_be_bytes());
        return;
    }

    // Evict any prior active client immediately and serialize handoff under `active_session`
    // so the exiting session finishes releasing its FrameTap ring & input state BEFORE this
    // new session acquires capture ownership or publishes inputs.
    let (my_gen, old_sock) = {
        let mut g = shared.lock();
        g.disconnect_gen = g.disconnect_gen.wrapping_add(1);
        shared_rev.fetch_add(1, Ordering::Release);
        (g.disconnect_gen, g.active_sock.take())
    };
    if let Some(s) = old_sock {
        let _ = s.shutdown(Shutdown::Both);
    }
    let _session_guard = active_session.lock();

    let (preset, game_title, https_url, input_enabled) = {
        let mut g = shared.lock();
        if g.disconnect_gen != my_gen || stop.load(Ordering::Acquire) {
            return;
        }
        g.active_sock = conn.get_ref().try_clone().ok();
        if let Some(p) = QualityPreset::parse(&hello.quality) {
            g.config.preset = p;
            g.status.preset = p;
        }
        (
            g.config.preset,
            g.config.game_title.clone(),
            g.status.https_url.clone(),
            g.config.input_enabled,
        )
    };

    let (cur_w, cur_h) = clamp_companion_viewport(hello.width, hello.height, preset);
    let cur_hz = hello.refresh_hz.clamp(30, 144);
    let device_name = if hello.device.trim().is_empty() {
        "Companion Device".to_string()
    } else {
        hello.device.chars().take(48).collect()
    };

    let enc = SessionEncoder::new(&hello, cur_w, cur_h, cur_hz, preset);
    let active_codec = enc.active_codec();
    let encoder_label = enc.backend_name().to_string();

    let admitted = {
        let mut g = shared.lock();
        if g.disconnect_gen != my_gen || stop.load(Ordering::Acquire) {
            false
        } else {
            g.status.connected = true;
            connected.store(true, Ordering::Release);
            g.status.device_name = device_name.clone();
            g.status.viewport = (cur_w, cur_h);
            g.status.refresh_hz = cur_hz;
            g.status.codec = active_codec;
            g.status.encoder_name = encoder_label.clone();
            g.status.client_renderer = hello.renderer.chars().take(32).collect();
            g.push_event(CompanionEvent::Connected {
                device: device_name,
                width: cur_w,
                height: cur_h,
                refresh_hz: cur_hz,
            });
            true
        }
    };
    if !admitted {
        let _ = conn.get_ref().shutdown(Shutdown::Both);
        input.clear_all();
        finish_session(&shared, &connected, None, &source_ack_cv, my_gen);
        return;
    }

    // Split connection into independent blocking reader & writer halves.
    // Use a 1 s hard write timeout; on any write error (including timeout) we tear down
    // immediately rather than risking a half-written WebSocket frame or TLS 1.3 record.
    let Ok((reader, mut writer)) = conn.into_split() else {
        input.clear_all();
        finish_session(&shared, &connected, None, &source_ack_cv, my_gen);
        return;
    };
    let _ = reader.get_ref().set_read_timeout(None);
    let _ = writer
        .get_ref()
        .set_write_timeout(Some(Duration::from_secs(1)));

    let start_epoch = Instant::now();
    let mut st = SessionLoopState {
        my_gen,
        game_title,
        https_url,
        input_enabled,
        cur_w,
        cur_h,
        cur_hz,
        last_preset: preset,
        last_shared_rev: u64::MAX,
        last_source_rev: u64::MAX,
        cached_source: None,
        tap_misses: 0,
        seq: 1,
        start_epoch,
        last_status_push: Instant::now(),
        abr: AbrController::new(preset, cur_hz),
        tap: FrameTap::new(),
        enc,
        drained_mailbox: ReaderMailbox::default(),
        encode_packets: Vec::new(),
    };

    if !send_server_state(&mut writer, &st) {
        let _ = writer.get_ref().shutdown(Shutdown::Both);
        input.clear_all();
        finish_session(&shared, &connected, None, &source_ack_cv, my_gen);
        return;
    }

    let rx_closed = Arc::new(AtomicBool::new(false));
    let mailbox = Arc::new(Mutex::new(ReaderMailbox::default()));
    let mailbox_dirty = Arc::new(AtomicBool::new(false));
    let Some(rx_thread) = spawn_reader_thread(
        io::BufReader::new(io::Cursor::new(leftover).chain(reader)),
        Arc::clone(&stop),
        Arc::clone(&rx_closed),
        Arc::clone(&input),
        Arc::clone(&mailbox),
        Arc::clone(&mailbox_dirty),
        Arc::clone(&session_wake),
        start_epoch,
    ) else {
        let _ = writer.get_ref().shutdown(Shutdown::Both);
        input.clear_all();
        finish_session(&shared, &connected, None, &source_ack_cv, my_gen);
        return;
    };

    while !stop.load(Ordering::Acquire) && !rx_closed.load(Ordering::Acquire) {
        let wake_seq = session_wake.snapshot();
        if !sync_host_changes(
            &mut writer,
            &shared,
            &shared_rev,
            &source_ack,
            &source_ack_cv,
            &mut st,
        ) {
            break;
        }
        if !drain_mailbox(&mut writer, &shared, &mailbox, &mailbox_dirty, &mut st) {
            break;
        }
        if let Some(rumble) = input.take_rumble() {
            let pkt = encode_rumble(rumble.low_freq, rumble.high_freq, rumble.duration_ms);
            if ws::write_frame(&mut writer, ws::OP_BINARY, &pkt).is_err() {
                break;
            }
        }
        let mut now = Instant::now();
        if !pump_video_frame(&mut writer, &mut st, &mut now) {
            break;
        }
        if st.enc.take_codec_changed() && !send_server_state(&mut writer, &st) {
            break;
        }
        if now.saturating_duration_since(st.last_status_push) >= STATUS_PUSH_INTERVAL {
            st.last_status_push = now;
            let tel = st.abr.telemetry();
            let mut g = shared.lock();
            if g.disconnect_gen == st.my_gen {
                g.status.telemetry = tel;
                g.status.codec = st.enc.active_codec();
                let name = st.enc.backend_name();
                if g.status.encoder_name != name {
                    g.status.encoder_name.clear();
                    g.status.encoder_name.push_str(name);
                }
            }
        }
        let status_rem =
            STATUS_PUSH_INTERVAL.saturating_sub(now.saturating_duration_since(st.last_status_push));
        let wait_dur = if st.cached_source.is_some() {
            let frame_wait = st.abr.next_frame_wait(now);
            let target = if frame_wait.is_zero() {
                poll_interval_with_backoff(active_source_poll_interval(st.cur_hz), st.tap_misses)
            } else {
                frame_wait
            };
            target.min(status_rem)
        } else {
            status_rem
        };
        if session_wake.wait_since(wake_seq, wait_dur) && st.tap_misses > 0 {
            st.tap_misses = 0;
        }
    }

    // Release active ring flags, join the reader, and unconditionally clear stale remote
    // inputs while still holding `_session_guard` so an incoming evicted replacement client
    // starts from a clean slate with zero ring or input overlap.
    st.tap.release_active_ring();
    let _ = writer.get_ref().shutdown(Shutdown::Both);
    let _ = rx_thread.join();
    input.clear_all();
    finish_session(
        &shared,
        &connected,
        Some(&source_ack),
        &source_ack_cv,
        my_gen,
    );
}

fn send_server_state(writer: &mut MaybeTlsWriter, st: &SessionLoopState) -> bool {
    let msg = encode_server_state(&ServerStateMsg {
        game_title: st.game_title.clone(),
        codec: st.enc.active_codec().label().to_string(),
        encoder: st.enc.backend_name().to_string(),
        width: st.cur_w,
        height: st.cur_h,
        fps: st.cur_hz,
        bitrate_kbps: st.abr.telemetry().bitrate_kbps,
        input_enabled: st.input_enabled,
        https_url: st.https_url.clone(),
    });
    ws::write_frame(writer, ws::OP_BINARY, &msg).is_ok()
}

#[expect(
    clippy::too_many_arguments,
    reason = "reader thread owns distinct Arc handles to shared session state"
)]
fn spawn_reader_thread<R: Read + Send + 'static>(
    mut reader: R,
    stop: Arc<AtomicBool>,
    rx_closed: Arc<AtomicBool>,
    input: Arc<CompanionInputState>,
    mailbox: Arc<Mutex<ReaderMailbox>>,
    mailbox_dirty: Arc<AtomicBool>,
    session_wake: Arc<SessionWake>,
    start_epoch: Instant,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("peerparty-companion-rx".into())
        .spawn(move || {
            let mut rx_buf = Vec::with_capacity(MAX_CLIENT_MSG_BYTES.min(256));
            while !stop.load(Ordering::Acquire) {
                let res = ws::read_frame_with_ping_into(
                    &mut reader,
                    MAX_CLIENT_MSG_BYTES,
                    &mut rx_buf,
                    |ping| {
                        let mut mb = mailbox.lock();
                        if mb.ws_pongs.len() < 8 {
                            mb.ws_pongs.push(WsPong::from_slice(ping));
                            mailbox_dirty.store(true, Ordering::Release);
                            drop(mb);
                            session_wake.notify();
                        }
                    },
                );
                match res {
                    Ok(Some(opcode)) => match opcode {
                        ws::OP_CLOSE => break,
                        ws::OP_PING => {
                            let mut mb = mailbox.lock();
                            if mb.ws_pongs.len() < 8 {
                                mb.ws_pongs.push(WsPong::from_slice(&rx_buf));
                                mailbox_dirty.store(true, Ordering::Release);
                                drop(mb);
                                session_wake.notify();
                            }
                        }
                        ws::OP_BINARY => {
                            if let Some(msg) = decode_client_msg(&rx_buf) {
                                dispatch_rx_msg(
                                    msg,
                                    &input,
                                    &mailbox,
                                    &mailbox_dirty,
                                    &session_wake,
                                    start_epoch,
                                );
                            }
                        }
                        _ => {}
                    },
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
            rx_closed.store(true, Ordering::Release);
            session_wake.notify();
        })
        .ok()
}

fn dispatch_rx_msg(
    msg: ClientMsg,
    input: &Arc<CompanionInputState>,
    mailbox: &Arc<Mutex<ReaderMailbox>>,
    mailbox_dirty: &AtomicBool,
    session_wake: &SessionWake,
    start_epoch: Instant,
) {
    match msg {
        ClientMsg::InputPad {
            buttons,
            left_trigger,
            right_trigger,
            thumb_lx,
            thumb_ly,
            thumb_rx,
            thumb_ry,
        } => {
            input.apply_pad(PadInput {
                buttons,
                left_trigger,
                right_trigger,
                thumb_lx,
                thumb_ly,
                thumb_rx,
                thumb_ry,
            });
        }
        ClientMsg::InputMouse {
            is_relative,
            x,
            y,
            dx,
            dy,
            wheel,
            buttons,
        } => {
            input.apply_mouse(MouseInput {
                is_relative,
                x,
                y,
                dx,
                dy,
                wheel,
                buttons_mask: buttons,
            });
        }
        ClientMsg::InputKey { down, vk } => {
            input.apply_key(down, vk);
        }
        ClientMsg::Ping { client_send_us } => {
            let recv_us = start_epoch.elapsed().as_micros() as u64;
            let mut mb = mailbox.lock();
            if mb.pongs.len() < 8 {
                mb.pongs.push((client_send_us, recv_us));
                mailbox_dirty.store(true, Ordering::Release);
                drop(mb);
                session_wake.notify();
            }
        }
        ClientMsg::Telemetry {
            rtt_us,
            jitter_us,
            decode_us,
            render_us,
            fps_x10,
            dropped,
            decode_queue,
            rx_kbps,
        } => {
            let mut mb = mailbox.lock();
            if mb.telemetry.len() < 8 {
                mb.telemetry.push(TelemetrySample {
                    rtt_us,
                    jitter_us,
                    decode_us,
                    render_us,
                    fps_x10,
                    dropped,
                    decode_queue,
                    rx_kbps,
                });
                mailbox_dirty.store(true, Ordering::Release);
                drop(mb);
                session_wake.notify();
            }
        }
        ClientMsg::Pli { .. } => {
            let mut mb = mailbox.lock();
            mb.pli_requested = true;
            mailbox_dirty.store(true, Ordering::Release);
            drop(mb);
            session_wake.notify();
        }
        ClientMsg::Resize(r) => {
            let mut mb = mailbox.lock();
            if mb.resizes.len() < 8 {
                mb.resizes.push(r);
                mailbox_dirty.store(true, Ordering::Release);
                drop(mb);
                session_wake.notify();
            }
        }
        ClientMsg::Hello(_) => {}
    }
}

fn sync_host_changes(
    writer: &mut MaybeTlsWriter,
    shared: &Arc<Mutex<SharedState>>,
    shared_rev: &AtomicU64,
    source_ack: &AtomicU64,
    source_ack_cv: &Condvar,
    st: &mut SessionLoopState,
) -> bool {
    let rev_now = shared_rev.load(Ordering::Acquire);
    if rev_now == st.last_shared_rev {
        return true;
    }
    st.last_shared_rev = rev_now;
    let state_changed = {
        let g = shared.lock();
        if g.disconnect_gen != st.my_gen {
            return false;
        }
        if g.source_rev != st.last_source_rev {
            st.last_source_rev = g.source_rev;
            st.tap.release_active_ring();
            st.cached_source = g.source.clone();
            st.tap_misses = 0;
            st.tap.reset();
            st.abr.request_keyframe();
            source_ack.store(st.last_source_rev, Ordering::Release);
            source_ack_cv.notify_all();
        }
        let mut changed = false;
        if g.config.preset != st.last_preset {
            st.last_preset = g.config.preset;
            st.abr.set_preset(st.last_preset);
            changed = true;
        }
        if g.config.input_enabled != st.input_enabled {
            st.input_enabled = g.config.input_enabled;
            changed = true;
        }
        changed
    };
    !state_changed || send_server_state(writer, st)
}

fn drain_mailbox(
    writer: &mut MaybeTlsWriter,
    shared: &Arc<Mutex<SharedState>>,
    mailbox: &Arc<Mutex<ReaderMailbox>>,
    mailbox_dirty: &AtomicBool,
    st: &mut SessionLoopState,
) -> bool {
    if !mailbox_dirty.load(Ordering::Acquire) {
        return true;
    }
    st.drained_mailbox.clear();
    {
        let mut mb = mailbox.lock();
        mailbox_dirty.store(false, Ordering::Release);
        std::mem::swap(&mut *mb, &mut st.drained_mailbox);
    }
    for pong in st.drained_mailbox.ws_pongs.drain(..) {
        if ws::write_frame(writer, ws::OP_PONG, pong.as_slice()).is_err() {
            return false;
        }
    }
    for (client_send_us, recv_us) in st.drained_mailbox.pongs.drain(..) {
        let send_us = st.start_epoch.elapsed().as_micros() as u64;
        let pong = encode_pong(client_send_us, recv_us, send_us);
        if ws::write_frame(writer, ws::OP_BINARY, &pong).is_err() {
            return false;
        }
    }
    for t in st.drained_mailbox.telemetry.drain(..) {
        st.abr.on_telemetry(TelemetryInput {
            rtt_us: t.rtt_us,
            jitter_us: t.jitter_us,
            decode_us: t.decode_us,
            render_us: t.render_us,
            fps_x10: t.fps_x10,
            dropped: t.dropped,
            decode_queue: t.decode_queue,
            rx_kbps: t.rx_kbps,
        });
    }
    if std::mem::take(&mut st.drained_mailbox.pli_requested) {
        st.abr.request_keyframe();
    }
    let mut need_send_state = false;
    for r in st.drained_mailbox.resizes.drain(..) {
        let mut g = shared.lock();
        if g.disconnect_gen != st.my_gen {
            return false;
        }
        if let Some(p) = QualityPreset::parse(&r.quality) {
            if p != st.last_preset {
                need_send_state = true;
            }
            g.config.preset = p;
            g.status.preset = p;
            st.last_preset = p;
            st.abr.set_preset(p);
        }
        if r.width == 0 || r.height == 0 {
            continue;
        }
        let (nw, nh) = clamp_companion_viewport(r.width, r.height, g.config.preset);
        let nhz = if r.refresh_hz >= 30 {
            r.refresh_hz.clamp(30, 144)
        } else {
            st.cur_hz
        };
        if (nw, nh, nhz) != (st.cur_w, st.cur_h, st.cur_hz) {
            let hz_changed = nhz != st.cur_hz;
            st.cur_w = nw;
            st.cur_h = nh;
            st.cur_hz = nhz;
            g.status.viewport = (st.cur_w, st.cur_h);
            g.status.refresh_hz = st.cur_hz;
            g.push_event(CompanionEvent::Resized {
                width: st.cur_w,
                height: st.cur_h,
                refresh_hz: st.cur_hz,
            });
            if hz_changed {
                st.enc.set_fps(st.cur_hz);
            }
            st.abr.set_target_fps(st.cur_hz);
            st.abr.request_keyframe();
        }
    }
    st.drained_mailbox.clear();
    !need_send_state || send_server_state(writer, st)
}

fn pump_video_frame(
    writer: &mut MaybeTlsWriter,
    st: &mut SessionLoopState,
    now: &mut Instant,
) -> bool {
    if !st.abr.ready_for_frame(*now) {
        return true;
    }
    let Some(src) = st.cached_source.as_ref() else {
        return true;
    };
    let Some(frame) = st.tap.grab_ref(src) else {
        st.tap_misses = st.tap_misses.saturating_add(1);
        return true;
    };
    let (Ok(frame_w), Ok(frame_h)) = (u16::try_from(frame.width), u16::try_from(frame.height))
    else {
        st.tap_misses = st.tap_misses.saturating_add(1);
        return true;
    };
    let cap_us = st.start_epoch.elapsed().as_micros() as u64;
    let dec = st.abr.next_decision();
    let enc_t0 = Instant::now();
    st.enc.encode(
        &frame,
        dec.bitrate_kbps,
        dec.tile_quality,
        dec.force_keyframe,
        &mut st.encode_packets,
    );
    let enc_us = enc_t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
    let mut total_bytes = 0usize;
    for &(msg_type, flags, ref payload) in &st.encode_packets {
        if payload.is_empty() {
            continue;
        }
        let hdr = encode_video_header(VideoPacketHeader {
            msg_type,
            flags,
            seq: st.seq,
            capture_us: cap_us,
            encode_us: enc_us,
            width: frame_w,
            height: frame_h,
        });
        st.seq = st.seq.wrapping_add(1);
        total_bytes = total_bytes
            .saturating_add(hdr.len())
            .saturating_add(payload.len());
        let write_t0 = Instant::now();
        if ws::write_frame_with_prefix(writer, ws::OP_BINARY, &hdr, payload).is_err() {
            // Never continue after a failed or timed-out `write_all`: a partial TLS record
            // or WebSocket frame would permanently desynchronize the wire stream.
            return false;
        }
        if write_t0.elapsed() >= WRITE_BACKPRESSURE_THRESHOLD {
            st.abr.note_send_backpressure();
        }
    }
    update_miss_count(&mut st.tap_misses, total_bytes);
    if total_bytes > 0 {
        let _ = writer.flush();
        *now = Instant::now();
        st.abr.note_frame_sent(enc_us, total_bytes, *now);
    }
    true
}

fn finish_session(
    shared: &Arc<Mutex<SharedState>>,
    connected: &AtomicBool,
    source_ack: Option<&AtomicU64>,
    source_ack_cv: &Condvar,
    my_gen: u64,
) {
    let mut g = shared.lock();
    if let Some(ack) = source_ack {
        ack.store(g.source_rev, Ordering::Release);
    }
    if g.disconnect_gen == my_gen {
        g.active_sock = None;
        g.status.connected = false;
        connected.store(false, Ordering::Release);
        g.status.device_name.clear();
        g.status.client_renderer.clear();
        g.status.codec = ActiveCodec::Idle;
        g.status.telemetry = Default::default();
        g.push_event(CompanionEvent::Disconnected);
    }
    source_ack_cv.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miss_count_and_backoff_ramp_on_empty_encodes_and_reset_on_emit() {
        let base = Duration::from_millis(2);
        let mut misses = 0u32;
        assert_eq!(poll_interval_with_backoff(base, misses), base);

        for _ in 0..15 {
            update_miss_count(&mut misses, 0);
        }
        assert_eq!(misses, 15);
        assert_eq!(poll_interval_with_backoff(base, misses), base);

        update_miss_count(&mut misses, 0);
        assert_eq!(misses, 16);
        assert_eq!(
            poll_interval_with_backoff(base, misses),
            Duration::from_millis(8)
        );

        for _ in 0..16 {
            update_miss_count(&mut misses, 0);
        }
        assert_eq!(misses, 32);
        assert_eq!(
            poll_interval_with_backoff(base, misses),
            Duration::from_millis(12)
        );

        for _ in 0..32 {
            update_miss_count(&mut misses, 0);
        }
        assert_eq!(misses, 64);
        assert_eq!(
            poll_interval_with_backoff(base, misses),
            Duration::from_millis(33)
        );

        for _ in 0..64 {
            update_miss_count(&mut misses, 0);
        }
        assert_eq!(misses, 128);
        assert_eq!(
            poll_interval_with_backoff(base, misses),
            Duration::from_millis(50)
        );

        // Emitting any video bytes resets miss count immediately for full frame cadence.
        update_miss_count(&mut misses, 512);
        assert_eq!(misses, 0);
        assert_eq!(poll_interval_with_backoff(base, misses), base);
    }
}
