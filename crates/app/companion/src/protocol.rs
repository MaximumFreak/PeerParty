//! Compact binary wire protocol (`PPCS` v1) carried over the Companion Screen WebSocket.
//!
//! Designed for minimal serialization overhead and microsecond clock-sync telemetry:
//! every video frame carries `capture_us` and `encode_us` so the browser renders an exact
//! glass-to-glass pipeline breakdown (`Encode | Net | Decode | Render`), and input packets
//! are fixed-size 4–17 byte binary frames with zero JSON parsing on the hot path.

use serde::{Deserialize, Serialize};

// --- Host -> Client message tags --------------------------------------------------------

/// Hardware-encoded H.264 Annex-B access unit (for WebCodecs `VideoDecoder`).
pub const MSG_VIDEO_H264: u8 = 0x01;
/// Hardware-encoded HEVC (H.265) Annex-B access unit (for WebCodecs `VideoDecoder`).
pub const MSG_VIDEO_HEVC: u8 = 0x02;
/// Adaptive dirty-tile baseline JPEG frame (universal zero-dependency fallback).
pub const MSG_VIDEO_TILES: u8 = 0x03;
/// Fragmented MP4 (`ftyp+moov` or `moof+mdat`) H.264 box for plain-HTTP MSE browsers.
pub const MSG_VIDEO_FMP4: u8 = 0x04;
/// NTP-style 4-timestamp clock sync Pong reply.
pub const MSG_PONG: u8 = 0x06;
/// Gamepad rumble haptic feedback pulse to forward to the companion controller/phone.
pub const MSG_RUMBLE: u8 = 0x07;
/// UTF-8 JSON server state update (codec, encoder backend, ABR target, game title).
pub const MSG_SERVER_STATE: u8 = 0x08;

/// Video frame flag bit: frame is an IDR / full refresh keyframe.
pub const VIDEO_FLAG_KEYFRAME: u8 = 1 << 0;
/// Video frame flag bit: fMP4 initialization segment (`ftyp+moov`).
pub const VIDEO_FLAG_FMP4_INIT: u8 = 1 << 1;

// --- Client -> Host message tags --------------------------------------------------------

/// UTF-8 JSON client capability & pairing handshake.
pub const MSG_HELLO: u8 = 0x10;
/// Microsecond client clock-sync Ping.
pub const MSG_PING: u8 = 0x11;
/// Compact binary client telemetry report (RTT, jitter, decode/render ms, fps, drops).
pub const MSG_TELEMETRY: u8 = 0x12;
/// Picture Loss Indication: requests an immediate IDR / full refresh frame.
pub const MSG_PLI: u8 = 0x13;
/// Remote gamepad state (14 bytes total).
pub const MSG_INPUT_PAD: u8 = 0x14;
/// Remote mouse move/delta/buttons/wheel (17 bytes total).
pub const MSG_INPUT_MOUSE: u8 = 0x15;
/// Remote keyboard key down/up (4 bytes total).
pub const MSG_INPUT_KEY: u8 = 0x16;
/// UTF-8 JSON dynamic viewport / quality / codec update.
pub const MSG_RESIZE: u8 = 0x17;

/// Maximum incoming client WebSocket payload allowed (prevents memory DoS on LAN).
pub const MAX_CLIENT_MSG_BYTES: usize = 16 * 1024;

/// Capabilities and pairing credentials sent by the browser right after WebSocket open.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientHello {
    /// Pairing token from `#t=` or 6-character manual PIN.
    pub token: String,
    /// Friendly device/browser label (e.g. `"iPadOS Safari"`, `"Android Chrome"`).
    pub device: String,
    /// Logical viewport width * DPR capped by client.
    pub width: u32,
    /// Logical viewport height * DPR capped by client.
    pub height: u32,
    /// Device pixel ratio.
    pub dpr: f32,
    /// Display refresh rate in Hz (`60`, `90`, `120`, `144`).
    pub refresh_hz: u32,
    /// True when browser supports WebCodecs `VideoDecoder` with H.264 hardware decode.
    pub webcodecs_h264: bool,
    /// True when browser supports WebCodecs `VideoDecoder` with HEVC hardware decode.
    pub webcodecs_hevc: bool,
    /// True when browser supports `MediaSource` H.264 fMP4 decoding.
    pub mse_h264: bool,
    /// True when browser initialized WebGPU.
    pub webgpu: bool,
    /// True when browser initialized WebGL2.
    pub webgl2: bool,
    /// Human-readable renderer string (`"WebGPU + CAS"`, `"WebGL2 + CAS"`, `"Canvas 2D"`).
    pub renderer: String,
    /// Optional preferred quality preset name.
    pub quality: String,
}

/// Dynamic resize / preset update sent when a tablet rotates or resizes.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientResize {
    /// New target width in pixels.
    pub width: u32,
    /// New target height in pixels.
    pub height: u32,
    /// Updated refresh rate in Hz.
    pub refresh_hz: u32,
    /// Optional quality preset change.
    pub quality: String,
}

/// Server metadata message sent after pairing and whenever encoder/ABR state changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerStateMsg {
    /// Active game display title.
    pub game_title: String,
    /// Negotiated codec wire label (`"h264_webcodecs"`, `"hevc_webcodecs"`, `"h264_mse"`, `"delta_tiles"`).
    pub codec: String,
    /// Active host encoder backend label.
    pub encoder: String,
    /// Virtual display width in pixels.
    pub width: u32,
    /// Virtual display height in pixels.
    pub height: u32,
    /// Target FPS.
    pub fps: u32,
    /// Current ABR target bitrate in kbps.
    pub bitrate_kbps: u32,
    /// Whether remote input forwarding is enabled on the host.
    pub input_enabled: bool,
    /// HTTPS URL on the same port (so plain-HTTP clients can offer 1-tap upgrade).
    pub https_url: String,
}

/// Decoded client-to-host binary message.
#[derive(Clone, Debug)]
pub enum ClientMsg {
    /// Pairing & capability hello.
    Hello(ClientHello),
    /// Clock sync ping with client timestamp in microseconds.
    Ping {
        /// Client monotonic timestamp in microseconds.
        client_send_us: u64,
    },
    /// Periodic client telemetry feedback for the VR ABR loop.
    Telemetry {
        /// Measured RTT in microseconds.
        rtt_us: u32,
        /// Measured inter-arrival jitter in microseconds.
        jitter_us: u32,
        /// Smoothed client decode duration in microseconds.
        decode_us: u32,
        /// Smoothed client GPU render duration in microseconds.
        render_us: u32,
        /// Achieved client FPS multiplied by 10.
        fps_x10: u16,
        /// Frames dropped since last report.
        dropped: u16,
        /// Current client decoder queue depth.
        decode_queue: u8,
        /// Measured receive throughput in kbps.
        rx_kbps: u32,
    },
    /// Picture Loss Indication requesting an immediate keyframe.
    Pli {
        /// Last cleanly decoded frame sequence number.
        last_good_seq: u32,
    },
    /// Compact gamepad state update.
    InputPad {
        /// XInput-compatible button bitmask.
        buttons: u32,
        /// Left trigger (`0..=255`).
        left_trigger: u8,
        /// Right trigger (`0..=255`).
        right_trigger: u8,
        /// Left stick X (`-32768..=32767`).
        thumb_lx: i16,
        /// Left stick Y (`-32768..=32767`).
        thumb_ly: i16,
        /// Right stick X (`-32768..=32767`).
        thumb_rx: i16,
        /// Right stick Y (`-32768..=32767`).
        thumb_ry: i16,
    },
    /// Compact mouse state update.
    InputMouse {
        /// True when pointer lock relative mode is active.
        is_relative: bool,
        /// Absolute cursor X in virtual display pixels.
        x: i32,
        /// Absolute cursor Y in virtual display pixels.
        y: i32,
        /// Relative X delta.
        dx: i16,
        /// Relative Y delta.
        dy: i16,
        /// Scroll wheel delta (Win32 WHEEL_DELTA units).
        wheel: i16,
        /// Mouse button bitmask (`bit0=L, bit1=R, bit2=M, bit3=X1, bit4=X2`).
        buttons: u8,
    },
    /// Compact keyboard key event.
    InputKey {
        /// True for key-down, false for key-up.
        down: bool,
        /// Win32 virtual-key code (`0..=255`).
        vk: u16,
    },
    /// Dynamic viewport or quality change.
    Resize(ClientResize),
}

/// Header fields for an encoded video packet frame.
#[derive(Clone, Copy, Debug)]
pub struct VideoPacketHeader {
    /// Message type tag (`MSG_VIDEO_*`).
    pub msg_type: u8,
    /// Video frame flag bits (`VIDEO_FLAG_*`).
    pub flags: u8,
    /// Monotonic packet sequence number.
    pub seq: u32,
    /// Host capture timestamp in microseconds.
    pub capture_us: u64,
    /// Host encode duration in microseconds.
    pub encode_us: u32,
    /// Frame width in pixels.
    pub width: u16,
    /// Frame height in pixels.
    pub height: u16,
}

/// Encodes the 22-byte video packet header into a stack array.
pub fn encode_video_header(header: VideoPacketHeader) -> [u8; 22] {
    let mut out = [0u8; 22];
    out[0] = header.msg_type;
    out[1] = header.flags;
    out[2..6].copy_from_slice(&header.seq.to_le_bytes());
    out[6..14].copy_from_slice(&header.capture_us.to_le_bytes());
    out[14..18].copy_from_slice(&header.encode_us.to_le_bytes());
    out[18..20].copy_from_slice(&header.width.to_le_bytes());
    out[20..22].copy_from_slice(&header.height.to_le_bytes());
    out
}

/// Encodes a video packet header + payload into `out` (reusing allocation).
pub fn encode_video_packet(header: VideoPacketHeader, payload: &[u8], out: &mut Vec<u8>) {
    let hdr = encode_video_header(header);
    out.clear();
    out.reserve(hdr.len() + payload.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(payload);
}

/// Encodes an NTP-style 4-timestamp clock sync Pong frame (25 bytes).
pub fn encode_pong(client_send_us: u64, host_recv_us: u64, host_send_us: u64) -> [u8; 25] {
    let mut out = [0u8; 25];
    out[0] = MSG_PONG;
    out[1..9].copy_from_slice(&client_send_us.to_le_bytes());
    out[9..17].copy_from_slice(&host_recv_us.to_le_bytes());
    out[17..25].copy_from_slice(&host_send_us.to_le_bytes());
    out
}

/// Encodes a controller rumble command (7 bytes).
pub fn encode_rumble(low_freq: u16, high_freq: u16, duration_ms: u16) -> [u8; 7] {
    let mut out = [0u8; 7];
    out[0] = MSG_RUMBLE;
    out[1..3].copy_from_slice(&low_freq.to_le_bytes());
    out[3..5].copy_from_slice(&high_freq.to_le_bytes());
    out[5..7].copy_from_slice(&duration_ms.to_le_bytes());
    out
}

/// Encodes a JSON server state message.
pub fn encode_server_state(state: &ServerStateMsg) -> Vec<u8> {
    let json = serde_json::to_vec(state).unwrap_or_default();
    let mut out = Vec::with_capacity(1 + json.len());
    out.push(MSG_SERVER_STATE);
    out.extend_from_slice(&json);
    out
}

/// Parses a bounded binary client message. Returns `None` on malformed or oversized input.
pub fn decode_client_msg(data: &[u8]) -> Option<ClientMsg> {
    if data.len() > MAX_CLIENT_MSG_BYTES {
        return None;
    }
    let (&tag, body) = data.split_first()?;
    match tag {
        MSG_HELLO => {
            let hello: ClientHello = serde_json::from_slice(body).ok()?;
            Some(ClientMsg::Hello(hello))
        }
        MSG_PING => {
            let client_send_us = u64::from_le_bytes(body.get(..8)?.try_into().ok()?);
            Some(ClientMsg::Ping { client_send_us })
        }
        MSG_TELEMETRY => Some(ClientMsg::Telemetry {
            rtt_us: u32::from_le_bytes(body.get(0..4)?.try_into().ok()?),
            jitter_us: u32::from_le_bytes(body.get(4..8)?.try_into().ok()?),
            decode_us: u32::from_le_bytes(body.get(8..12)?.try_into().ok()?),
            render_us: u32::from_le_bytes(body.get(12..16)?.try_into().ok()?),
            fps_x10: u16::from_le_bytes(body.get(16..18)?.try_into().ok()?),
            dropped: u16::from_le_bytes(body.get(18..20)?.try_into().ok()?),
            decode_queue: *body.get(20)?,
            rx_kbps: u32::from_le_bytes(body.get(21..25)?.try_into().ok()?),
        }),
        MSG_PLI => {
            let last_good_seq = u32::from_le_bytes(body.get(..4)?.try_into().ok()?);
            Some(ClientMsg::Pli { last_good_seq })
        }
        MSG_INPUT_PAD => Some(ClientMsg::InputPad {
            buttons: u32::from_le_bytes(body.get(0..4)?.try_into().ok()?),
            left_trigger: *body.get(4)?,
            right_trigger: *body.get(5)?,
            thumb_lx: i16::from_le_bytes(body.get(6..8)?.try_into().ok()?),
            thumb_ly: i16::from_le_bytes(body.get(8..10)?.try_into().ok()?),
            thumb_rx: i16::from_le_bytes(body.get(10..12)?.try_into().ok()?),
            thumb_ry: i16::from_le_bytes(body.get(12..14)?.try_into().ok()?),
        }),
        MSG_INPUT_MOUSE => Some(ClientMsg::InputMouse {
            is_relative: (*body.first()? & 1) != 0,
            x: i32::from_le_bytes(body.get(1..5)?.try_into().ok()?),
            y: i32::from_le_bytes(body.get(5..9)?.try_into().ok()?),
            dx: i16::from_le_bytes(body.get(9..11)?.try_into().ok()?),
            dy: i16::from_le_bytes(body.get(11..13)?.try_into().ok()?),
            wheel: i16::from_le_bytes(body.get(13..15)?.try_into().ok()?),
            buttons: *body.get(15)?,
        }),
        MSG_INPUT_KEY => Some(ClientMsg::InputKey {
            down: *body.first()? != 0,
            vk: u16::from_le_bytes(body.get(1..3)?.try_into().ok()?),
        }),
        MSG_RESIZE => {
            let resize: ClientResize = serde_json::from_slice(body).ok()?;
            Some(ClientMsg::Resize(resize))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_binary_input_and_telemetry() {
        let mut pad = vec![MSG_INPUT_PAD];
        pad.extend_from_slice(&0x1004u32.to_le_bytes());
        pad.push(255);
        pad.push(128);
        pad.extend_from_slice(&(-12345i16).to_le_bytes());
        pad.extend_from_slice(&23456i16.to_le_bytes());
        pad.extend_from_slice(&0i16.to_le_bytes());
        pad.extend_from_slice(&(-500i16).to_le_bytes());
        match decode_client_msg(&pad) {
            Some(ClientMsg::InputPad {
                buttons,
                left_trigger,
                right_trigger,
                thumb_lx,
                thumb_ly,
                thumb_ry,
                ..
            }) => {
                assert_eq!(buttons, 0x1004);
                assert_eq!(left_trigger, 255);
                assert_eq!(right_trigger, 128);
                assert_eq!(thumb_lx, -12345);
                assert_eq!(thumb_ly, 23456);
                assert_eq!(thumb_ry, -500);
            }
            other => panic!("unexpected: {other:?}"),
        }

        let mut tel = vec![MSG_TELEMETRY];
        tel.extend_from_slice(&4200u32.to_le_bytes());
        tel.extend_from_slice(&300u32.to_le_bytes());
        tel.extend_from_slice(&1800u32.to_le_bytes());
        tel.extend_from_slice(&900u32.to_le_bytes());
        tel.extend_from_slice(&599u16.to_le_bytes());
        tel.extend_from_slice(&0u16.to_le_bytes());
        tel.push(1);
        tel.extend_from_slice(&16500u32.to_le_bytes());
        assert!(matches!(
            decode_client_msg(&tel),
            Some(ClientMsg::Telemetry {
                rtt_us: 4200,
                fps_x10: 599,
                rx_kbps: 16500,
                ..
            })
        ));
    }

    #[test]
    fn rejects_malformed_and_oversized_messages() {
        assert!(decode_client_msg(&[]).is_none());
        assert!(decode_client_msg(&[MSG_INPUT_PAD, 1, 2]).is_none());
        let big = vec![MSG_HELLO; MAX_CLIENT_MSG_BYTES + 1];
        assert!(decode_client_msg(&big).is_none());
    }
}
