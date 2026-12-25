//! Active WebSocket streaming session loop with split blocking reader & writer threads.
//!
//! Splitting the TCP / TLS 1.3 stream right after authentication guarantees that:
//! - Incoming TLS records and WebSocket frames are read to completion with zero read-timeout
//!   truncation or cipher desync.
//! - Remote gamepad / mouse / keyboard packets apply immediately without waiting on video
//!   encoding, and immediately wake PeerParty's `InputHub`.
//! - The video capture/encode/write loop paces frames smoothly without blocking on socket reads.

use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use peerparty_base::sync::Mutex;

use crate::abr::{AbrController, TelemetryInput};
use crate::capture::{CompanionSource, FrameTap};
use crate::config::{ActiveCodec, QualityPreset, clamp_companion_viewport};
use crate::input::{CompanionInputState, MouseInput, PadInput};
use crate::protocol::{
    ClientHello, ClientMsg, ClientResize, MAX_CLIENT_MSG_BYTES, ServerStateMsg, VideoPacketHeader,
    decode_client_msg, encode_pong, encode_rumble, encode_server_state, encode_video_packet,
};
use crate::tls::{MaybeTlsReader, MaybeTlsStream, MaybeTlsWriter, constant_time_eq};
use crate::ws;

use super::encoder::SessionEncoder;
use super::{CompanionEvent, SharedState};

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

#[derive(Default)]
struct ReaderMailbox {
    pongs: Vec<(u64, u64)>,
    ws_pongs: Vec<Vec<u8>>,
    telemetry: Vec<TelemetrySample>,
    pli_requested: bool,
    resizes: Vec<ClientResize>,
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
    last_source_rev: u64,
    cached_source: Option<CompanionSource>,
    seq: u32,
    start_epoch: Instant,
    last_status_push: Instant,
    abr: AbrController,
    tap: FrameTap,
    enc: SessionEncoder,
    wire_buf: Vec<u8>,
}

fn authenticate(shared: &Arc<Mutex<SharedState>>, candidate: &str) -> bool {
    let mut g = shared.lock();
    let now = Instant::now();
    if let Some(until) = g.auth_blocked_until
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
    if ok {
        g.failed_auth_count = 0;
        g.auth_blocked_until = None;
    } else {
        g.failed_auth_count = g.failed_auth_count.saturating_add(1);
        if g.failed_auth_count >= 5 {
            g.auth_blocked_until = Some(now + Duration::from_secs(5));
        }
    }
    ok
}

fn read_initial_hello(conn: &mut MaybeTlsStream<TcpStream>) -> Option<ClientHello> {
    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(4)));
    match ws::read_frame(conn, MAX_CLIENT_MSG_BYTES) {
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
    stop: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    input: Arc<CompanionInputState>,
    active_session: Arc<Mutex<()>>,
    source_ack: Arc<AtomicU64>,
) {
    let Some(hello) = read_initial_hello(&mut conn) else {
        return;
    };
    if !authenticate(&shared, &hello.token) {
        let _ = ws::write_frame(&mut conn, ws::OP_CLOSE, &4001u16.to_be_bytes());
        return;
    }

    // Evict any prior active client immediately and serialize handoff under `active_session`
    // so the exiting session finishes releasing its FrameTap ring & input state BEFORE this
    // new session acquires capture ownership or publishes inputs.
    let (my_gen, old_sock) = {
        let mut g = shared.lock();
        g.disconnect_gen = g.disconnect_gen.wrapping_add(1);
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

    {
        let mut g = shared.lock();
        g.status.connected = true;
        g.status.device_name = device_name.clone();
        g.status.viewport = (cur_w, cur_h);
        g.status.refresh_hz = cur_hz;
        g.status.codec = active_codec;
        g.status.encoder_name = encoder_label.clone();
        g.status.client_renderer = hello.renderer.chars().take(32).collect();
        g.events.push(CompanionEvent::Connected {
            device: device_name,
            width: cur_w,
            height: cur_h,
            refresh_hz: cur_hz,
        });
    }

    // Split connection into independent blocking reader & writer halves.
    // Use a 1 s hard write timeout; on any write error (including timeout) we tear down
    // immediately rather than risking a half-written WebSocket frame or TLS 1.3 record.
    let Ok((reader, mut writer)) = conn.into_split() else {
        input.clear_all();
        finish_session(&shared, my_gen);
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
        last_source_rev: u64::MAX,
        cached_source: None,
        seq: 1,
        start_epoch,
        last_status_push: Instant::now(),
        abr: AbrController::new(preset, cur_hz),
        tap: FrameTap::new(),
        enc,
        wire_buf: Vec::with_capacity(64 * 1024),
    };

    if !send_server_state(&mut writer, &st) {
        let _ = writer.get_ref().shutdown(Shutdown::Both);
        input.clear_all();
        finish_session(&shared, my_gen);
        return;
    }

    let rx_closed = Arc::new(AtomicBool::new(false));
    let mailbox = Arc::new(Mutex::new(ReaderMailbox::default()));
    let Some(rx_thread) = spawn_reader_thread(
        reader,
        Arc::clone(&stop),
        Arc::clone(&rx_closed),
        Arc::clone(&input),
        Arc::clone(&mailbox),
        start_epoch,
    ) else {
        let _ = writer.get_ref().shutdown(Shutdown::Both);
        input.clear_all();
        finish_session(&shared, my_gen);
        return;
    };

    while !stop.load(Ordering::Acquire) && !rx_closed.load(Ordering::Acquire) {
        if !sync_host_changes(&shared, &source_ack, &mut st) {
            break;
        }
        if !drain_mailbox(&mut writer, &shared, &mailbox, &mut st) {
            break;
        }
        if let Some(rumble) = input.take_rumble() {
            let pkt = encode_rumble(rumble.low_freq, rumble.high_freq, rumble.duration_ms);
            if ws::write_frame(&mut writer, ws::OP_BINARY, &pkt).is_err() {
                break;
            }
        }
        if !pump_video_frame(&mut writer, &mut st) {
            break;
        }
        if st.enc.take_codec_changed() && !send_server_state(&mut writer, &st) {
            break;
        }
        if st.last_status_push.elapsed() >= Duration::from_millis(250) {
            st.last_status_push = Instant::now();
            let tel = st.abr.telemetry();
            let mut g = shared.lock();
            if g.disconnect_gen == st.my_gen {
                g.status.telemetry = tel;
                g.status.codec = st.enc.active_codec();
                g.status.encoder_name = st.enc.backend_name().to_string();
            }
        }
        thread::sleep(Duration::from_millis(1));
    }

    // Release active ring flags, join the reader, and unconditionally clear stale remote
    // inputs while still holding `_session_guard` so an incoming evicted replacement client
    // starts from a clean slate with zero ring or input overlap.
    st.tap.release_active_ring();
    let _ = writer.get_ref().shutdown(Shutdown::Both);
    let _ = rx_thread.join();
    input.clear_all();
    source_ack.store(shared.lock().source_rev, Ordering::Release);
    finish_session(&shared, my_gen);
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

fn spawn_reader_thread(
    mut reader: MaybeTlsReader,
    stop: Arc<AtomicBool>,
    rx_closed: Arc<AtomicBool>,
    input: Arc<CompanionInputState>,
    mailbox: Arc<Mutex<ReaderMailbox>>,
    start_epoch: Instant,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("peerparty-companion-rx".into())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                match ws::read_frame(&mut reader, MAX_CLIENT_MSG_BYTES) {
                    Ok(Some(frame)) => match frame.opcode {
                        ws::OP_CLOSE => break,
                        ws::OP_PING => {
                            let mut mb = mailbox.lock();
                            if mb.ws_pongs.len() < 8 {
                                mb.ws_pongs.push(frame.payload);
                            }
                        }
                        ws::OP_BINARY => {
                            if let Some(msg) = decode_client_msg(&frame.payload) {
                                dispatch_rx_msg(msg, &input, &mailbox, start_epoch);
                            }
                        }
                        _ => {}
                    },
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
            rx_closed.store(true, Ordering::Release);
        })
        .ok()
}

fn dispatch_rx_msg(
    msg: ClientMsg,
    input: &Arc<CompanionInputState>,
    mailbox: &Arc<Mutex<ReaderMailbox>>,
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
            }
        }
        ClientMsg::Pli { .. } => {
            mailbox.lock().pli_requested = true;
        }
        ClientMsg::Resize(r) => {
            let mut mb = mailbox.lock();
            if mb.resizes.len() < 8 {
                mb.resizes.push(r);
            }
        }
        ClientMsg::Hello(_) => {}
    }
}

fn sync_host_changes(
    shared: &Arc<Mutex<SharedState>>,
    source_ack: &AtomicU64,
    st: &mut SessionLoopState,
) -> bool {
    let g = shared.lock();
    if g.disconnect_gen != st.my_gen {
        return false;
    }
    if g.source_rev != st.last_source_rev {
        st.last_source_rev = g.source_rev;
        st.tap.release_active_ring();
        st.cached_source = g.source.clone();
        st.tap.reset();
        st.abr.request_keyframe();
        source_ack.store(st.last_source_rev, Ordering::Release);
    }
    if g.config.preset != st.last_preset {
        st.last_preset = g.config.preset;
        st.abr.set_preset(st.last_preset);
    }
    st.input_enabled = g.config.input_enabled;
    true
}

fn drain_mailbox(
    writer: &mut MaybeTlsWriter,
    shared: &Arc<Mutex<SharedState>>,
    mailbox: &Arc<Mutex<ReaderMailbox>>,
    st: &mut SessionLoopState,
) -> bool {
    let drained = {
        let mut mb = mailbox.lock();
        std::mem::take(&mut *mb)
    };
    for payload in drained.ws_pongs {
        if ws::write_frame(writer, ws::OP_PONG, &payload).is_err() {
            return false;
        }
    }
    for (client_send_us, recv_us) in drained.pongs {
        let send_us = st.start_epoch.elapsed().as_micros() as u64;
        let pong = encode_pong(client_send_us, recv_us, send_us);
        if ws::write_frame(writer, ws::OP_BINARY, &pong).is_err() {
            return false;
        }
    }
    for t in drained.telemetry {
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
    if drained.pli_requested {
        st.abr.request_keyframe();
    }
    for r in drained.resizes {
        let mut g = shared.lock();
        if let Some(p) = QualityPreset::parse(&r.quality) {
            g.config.preset = p;
            g.status.preset = p;
            st.last_preset = p;
            st.abr.set_preset(p);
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
            g.events.push(CompanionEvent::Resized {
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
    true
}

fn pump_video_frame(writer: &mut MaybeTlsWriter, st: &mut SessionLoopState) -> bool {
    let now = Instant::now();
    if !st.abr.ready_for_frame(now) {
        return true;
    }
    let Some(src) = st.cached_source.as_ref() else {
        return true;
    };
    let Some(frame) = st.tap.grab_ref(src) else {
        return true;
    };
    let cap_us = st.start_epoch.elapsed().as_micros() as u64;
    let dec = st.abr.next_decision();
    let enc_t0 = Instant::now();
    let packets = st.enc.encode(
        &frame,
        dec.bitrate_kbps,
        dec.tile_quality,
        dec.force_keyframe,
    );
    let enc_us = enc_t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
    let frame_w = frame.width as u16;
    let frame_h = frame.height as u16;
    let mut total_bytes = 0usize;
    for (msg_type, flags, payload) in packets {
        if payload.is_empty() {
            continue;
        }
        encode_video_packet(
            VideoPacketHeader {
                msg_type,
                flags,
                seq: st.seq,
                capture_us: cap_us,
                encode_us: enc_us,
                width: frame_w,
                height: frame_h,
            },
            &payload,
            &mut st.wire_buf,
        );
        st.seq = st.seq.wrapping_add(1);
        total_bytes = total_bytes.saturating_add(st.wire_buf.len());
        let write_t0 = Instant::now();
        if ws::write_frame(writer, ws::OP_BINARY, &st.wire_buf).is_err() {
            // Never continue after a failed or timed-out `write_all`: a partial TLS record
            // or WebSocket frame would permanently desynchronize the wire stream.
            return false;
        }
        if write_t0.elapsed() >= WRITE_BACKPRESSURE_THRESHOLD {
            st.abr.note_send_backpressure();
        }
    }
    if total_bytes > 0 {
        let _ = writer.flush();
        st.abr.note_frame_sent(enc_us, total_bytes, Instant::now());
    }
    true
}

fn finish_session(shared: &Arc<Mutex<SharedState>>, my_gen: u64) {
    let mut g = shared.lock();
    if g.disconnect_gen == my_gen {
        g.active_sock = None;
        g.status.connected = false;
        g.status.device_name.clear();
        g.status.client_renderer.clear();
        g.status.codec = ActiveCodec::Idle;
        g.status.telemetry = Default::default();
        g.events.push(CompanionEvent::Disconnected);
    }
}
