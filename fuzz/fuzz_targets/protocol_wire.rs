#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use peerparty_protocol::frame_ring::{RingPerfSummary, bytes_per_pixel, pixels_size, slot_bytes};
use peerparty_protocol::input_shm::{
    InputMode, PaneProjection, hid_instance, hid_instance_key, hid_key, kbm_device_key,
    wgi_stable_id,
};
use peerparty_protocol::ipc::{HookMsg, HostMsg, NoticeCode, read_line_capped};
use peerparty_protocol::json::Json;
use peerparty_protocol::transport::{IpcEndpoint, ShmBacking};

fuzz_target!(|data: &[u8]| {
    let mut buf = Vec::new();
    let mut cursor = Cursor::new(data);
    let _ = read_line_capped(&mut cursor, &mut buf, 4096);

    if let Ok(s) = std::str::from_utf8(data) {
        if let Some(j) = Json::parse(s) {
            let re = j.to_string();
            let _ = Json::parse(&re);
            let _ = HookMsg::from_json(&j);
            let _ = HostMsg::from_json(&j);
        }
        if let Some(ep) = IpcEndpoint::parse(s) {
            let re = ep.to_env_string();
            let _ = IpcEndpoint::parse(&re);
        }
        if let Some(shm) = ShmBacking::parse(s) {
            let re = shm.to_env_string();
            let _ = ShmBacking::parse(&re);
        }
        let _ = HookMsg::from_line(s);
        let _ = HostMsg::from_line(s);
        let _ = NoticeCode::parse(s);
        let _ = hid_instance(s);
        let _ = kbm_device_key(s);
        if let Some([b0, b1, b2, b3]) = data.first_chunk::<4>() {
            let vid = u16::from_le_bytes([*b0, *b1]);
            let pid = u16::from_le_bytes([*b2, *b3]);
            let _ = hid_key(vid, pid, s);
            let _ = hid_instance_key(vid, pid, s);
            let _ = wgi_stable_id(s, vid, pid, data.len());
        }
    }

    if let Some([b0, b1, b2, b3, b4, b5, b6, b7]) = data.first_chunk::<8>() {
        let a = u32::from_le_bytes([*b0, *b1, *b2, *b3]);
        let b = u32::from_le_bytes([*b4, *b5, *b6, *b7]);
        let _ = bytes_per_pixel(a);
        let _ = slot_bytes(a, b);
        let _ = pixels_size(a, b);
        let _ = InputMode::from_u32(a);
        let raw = u64::from_le_bytes([*b0, *b1, *b2, *b3, *b4, *b5, *b6, *b7]);
        let _ = RingPerfSummary::unpack(raw);
    }

    if let Some(bytes) = data.first_chunk::<16>() {
        let proj = PaneProjection {
            dest_x: i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            dest_y: i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            dest_w: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            dest_h: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            ..PaneProjection::default()
        };
        let _ = proj.project_to_client(10, 10, 1280, 720);
        let _ = proj.unproject_from_client(10, 10, 1280, 720);
        let _ = proj.project_clip_rect([0.1, 0.2, 0.8, 0.9]);
    }
});
