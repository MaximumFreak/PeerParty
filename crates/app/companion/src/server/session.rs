//! Active WebSocket streaming session loop (pairing auth, input polling, latest-frame
//! video encoding, VR ABR feedback, and rumble delivery).

use std::io::Write;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peerparty_base::sync::Mutex;

use crate::abr::AbrController;
use crate::capture::{CompanionSource, FrameTap};
use crate::config::{ActiveCodec, QualityPreset, clamp_companion_viewport};
use crate::input::CompanionInputState;
use crate::protocol::{
    ClientMsg, MAX_CLIENT_MSG_BYTES, ServerStateMsg, decode_client_msg, encode_pong, encode_rumble,
    encode_server_state, encode_video_packet,
};
use crate::tls::{MaybeTlsStream, constant_time_eq};
use crate::ws;

use super::encoder::SessionEncoder;
use super::{CompanionEvent, SharedState};

struct SessionLoopState {
    my_gen: u64,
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

pub(super) fn run_ws_session(
    mut conn: MaybeTlsStream<TcpStream>,
    stop: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    input: Arc<CompanionInputState>,
    active_ws: Arc<AtomicBool>,
) {
    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(4)));
    let hello = match ws::read_frame(&mut conn, MAX_CLIENT_MSG_BYTES) {
        Ok(Some(frame)) if frame.opcode == ws::OP_BINARY => match decode_client_msg(&frame.payload)
        {
            Some(ClientMsg::Hello(h)) => h,
            _ => return,
        },
        _ => return,
    };
    if !authenticate(&shared, &hello.token) {
        let _ = ws::write_frame(&mut conn, ws::OP_CLOSE, &4001u16.to_be_bytes());
        return;
    }

    let (my_gen, preset, game_title, https_url, input_enabled) = {
        let mut g = shared.lock();
        g.disconnect_gen = g.disconnect_gen.wrapping_add(1);
        if let Some(p) = QualityPreset::parse(&hello.quality) {
            g.config.preset = p;
            g.status.preset = p;
        }
        (
            g.disconnect_gen,
            g.config.preset,
            g.config.game_title.clone(),
            g.status.https_url.clone(),
            g.config.input_enabled,
        )
    };
    active_ws.store(true, Ordering::Release);

    let (cur_w, cur_h) = clamp_companion_viewport(hello.width, hello.height, preset);
    let cur_hz = hello.refresh_hz.clamp(30, 120);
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

    let state_msg = encode_server_state(&ServerStateMsg {
        game_title,
        codec: active_codec.label().to_string(),
        encoder: encoder_label,
        width: cur_w,
        height: cur_h,
        fps: cur_hz,
        bitrate_kbps: preset.bitrate_bounds_kbps().1,
        input_enabled,
        https_url,
    });
    if ws::write_frame(&mut conn, ws::OP_BINARY, &state_msg).is_err() {
        finish_session(&shared, &input, &active_ws, my_gen);
        return;
    }

    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(2)));
    let _ = conn
        .get_ref()
        .set_write_timeout(Some(Duration::from_millis(250)));

    let mut st = SessionLoopState {
        my_gen,
        cur_w,
        cur_h,
        cur_hz,
        last_preset: preset,
        last_source_rev: u64::MAX,
        cached_source: None,
        seq: 1,
        start_epoch: Instant::now(),
        last_status_push: Instant::now(),
        abr: AbrController::new(preset, cur_hz),
        tap: FrameTap::new(),
        enc,
        wire_buf: Vec::with_capacity(64 * 1024),
    };

    while !stop.load(Ordering::Acquire) {
        if !sync_host_changes(&shared, &mut st) {
            break;
        }
        if !drain_client_frames(&mut conn, &shared, &input, &mut st) {
            break;
        }
        if let Some(rumble) = input.take_rumble() {
            let pkt = encode_rumble(rumble.low_freq, rumble.high_freq, rumble.duration_ms);
            if ws::write_frame(&mut conn, ws::OP_BINARY, &pkt).is_err() {
                break;
            }
        }
        if !pump_video_frame(&mut conn, &mut st) {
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
    }

    finish_session(&shared, &input, &active_ws, my_gen);
}

fn sync_host_changes(shared: &Arc<Mutex<SharedState>>, st: &mut SessionLoopState) -> bool {
    let g = shared.lock();
    if g.disconnect_gen != st.my_gen {
        return false;
    }
    if g.source_rev != st.last_source_rev {
        st.last_source_rev = g.source_rev;
        st.cached_source = g.source.clone();
        st.tap.reset();
        st.abr.request_keyframe();
    }
    if g.config.preset != st.last_preset {
        st.last_preset = g.config.preset;
        st.abr.set_preset(st.last_preset);
    }
    true
}

fn drain_client_frames(
    conn: &mut MaybeTlsStream<TcpStream>,
    shared: &Arc<Mutex<SharedState>>,
    input: &Arc<CompanionInputState>,
    st: &mut SessionLoopState,
) -> bool {
    for _ in 0..16 {
        match ws::read_frame(conn, MAX_CLIENT_MSG_BYTES) {
            Ok(Some(frame)) => match frame.opcode {
                ws::OP_CLOSE => return false,
                ws::OP_PING => {
                    let _ = ws::write_frame(conn, ws::OP_PONG, &frame.payload);
                }
                ws::OP_BINARY => {
                    if let Some(msg) = decode_client_msg(&frame.payload)
                        && !handle_client_msg(conn, shared, input, st, msg)
                    {
                        return false;
                    }
                }
                _ => {}
            },
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
    true
}

fn handle_client_msg(
    conn: &mut MaybeTlsStream<TcpStream>,
    shared: &Arc<Mutex<SharedState>>,
    input: &Arc<CompanionInputState>,
    st: &mut SessionLoopState,
    msg: ClientMsg,
) -> bool {
    match msg {
        ClientMsg::Ping { client_send_us } => {
            let now_us = st.start_epoch.elapsed().as_micros() as u64;
            let pong = encode_pong(client_send_us, now_us, now_us);
            ws::write_frame(conn, ws::OP_BINARY, &pong).is_ok()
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
            st.abr.on_telemetry(
                rtt_us,
                jitter_us,
                decode_us,
                render_us,
                fps_x10,
                dropped,
                decode_queue,
                rx_kbps,
            );
            true
        }
        ClientMsg::Pli { .. } => {
            st.abr.request_keyframe();
            true
        }
        ClientMsg::InputPad {
            buttons,
            left_trigger,
            right_trigger,
            thumb_lx,
            thumb_ly,
            thumb_rx,
            thumb_ry,
        } => {
            input.apply_pad(
                buttons,
                left_trigger,
                right_trigger,
                thumb_lx,
                thumb_ly,
                thumb_rx,
                thumb_ry,
            );
            true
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
            input.apply_mouse(is_relative, x, y, dx, dy, wheel, buttons);
            true
        }
        ClientMsg::InputKey { down, vk } => {
            input.apply_key(down, vk);
            true
        }
        ClientMsg::Resize(r) => {
            let mut g = shared.lock();
            if let Some(p) = QualityPreset::parse(&r.quality) {
                g.config.preset = p;
                g.status.preset = p;
                st.last_preset = p;
                st.abr.set_preset(p);
            }
            let (nw, nh) = clamp_companion_viewport(r.width, r.height, g.config.preset);
            let nhz = if r.refresh_hz >= 30 {
                r.refresh_hz.clamp(30, 120)
            } else {
                st.cur_hz
            };
            if (nw, nh, nhz) != (st.cur_w, st.cur_h, st.cur_hz) {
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
                st.abr.set_target_fps(st.cur_hz);
                st.abr.request_keyframe();
            }
            true
        }
        ClientMsg::Hello(_) => true,
    }
}

fn pump_video_frame(conn: &mut MaybeTlsStream<TcpStream>, st: &mut SessionLoopState) -> bool {
    let now = Instant::now();
    if !st.abr.ready_for_frame(now) {
        return true;
    }
    let Some(src) = st.cached_source.as_ref() else {
        return true;
    };
    let Some(frame) = st.tap.grab(src) else {
        return true;
    };
    let cap_us = st.start_epoch.elapsed().as_micros() as u64;
    let dec = st.abr.next_decision();
    let enc_t0 = Instant::now();
    let packets = st.enc.encode(
        &frame.pixels,
        frame.stride,
        frame.width,
        frame.height,
        frame.is_bgra,
        dec.bitrate_kbps,
        dec.tile_quality,
        dec.force_keyframe,
    );
    let enc_us = enc_t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
    let mut total_bytes = 0usize;
    for (msg_type, flags, payload) in packets {
        if payload.is_empty() {
            continue;
        }
        encode_video_packet(
            msg_type,
            flags,
            st.seq,
            cap_us,
            enc_us,
            frame.width as u16,
            frame.height as u16,
            &payload,
            &mut st.wire_buf,
        );
        st.seq = st.seq.wrapping_add(1);
        total_bytes = total_bytes.saturating_add(st.wire_buf.len());
        if ws::write_frame(conn, ws::OP_BINARY, &st.wire_buf).is_err() {
            st.abr.note_send_backpressure();
            return false;
        }
    }
    if total_bytes > 0 {
        let _ = conn.flush();
        st.abr.note_frame_sent(enc_us, total_bytes, Instant::now());
    }
    true
}

fn finish_session(
    shared: &Arc<Mutex<SharedState>>,
    input: &Arc<CompanionInputState>,
    active_ws: &Arc<AtomicBool>,
    my_gen: u64,
) {
    input.clear_all();
    let mut g = shared.lock();
    if g.disconnect_gen == my_gen {
        active_ws.store(false, Ordering::Release);
        g.status.connected = false;
        g.status.device_name.clear();
        g.status.client_renderer.clear();
        g.status.codec = ActiveCodec::Idle;
        g.status.telemetry = Default::default();
        g.events.push(CompanionEvent::Disconnected);
    }
}
