//! Wire framing helpers for Normcore LAN data transport (`DATA_SOCK`).

pub(super) const WIRE_MAGIC: u8 = 0x4E; // 'N'
pub(super) const WIRE_VERSION: u8 = 1;

pub(super) const MSG_PERSISTENCE: u8 = 1;
pub(super) const MSG_RPC: u8 = 2;
pub(super) const MSG_SYNC_REQ: u8 = 3;
pub(super) const MSG_SYNC_HISTORY: u8 = 4;
pub(super) const MSG_SYNC_DONE: u8 = 5;

pub(super) const MAX_MSG_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn encode_data_msg(
    msg_type: u8,
    sender_cid: i32,
    reliable: bool,
    room_name: &str,
    payload: &[u8],
) -> Vec<u8> {
    let rb = room_name.as_bytes();
    let rlen = rb.len().min(u16::MAX as usize) as u16;
    let mut out = Vec::with_capacity(10 + usize::from(rlen) + payload.len());
    out.push(WIRE_MAGIC);
    out.push(WIRE_VERSION);
    out.push(msg_type);
    out.extend_from_slice(&sender_cid.to_le_bytes());
    out.push(u8::from(reliable));
    out.extend_from_slice(&rlen.to_le_bytes());
    out.extend_from_slice(&rb[..usize::from(rlen)]);
    out.extend_from_slice(payload);
    out
}

pub(super) fn encode_sync_req(requester_cid: i32, room_name: &str) -> Vec<u8> {
    let rb = room_name.as_bytes();
    let rlen = rb.len().min(u16::MAX as usize) as u16;
    let mut out = Vec::with_capacity(9 + usize::from(rlen));
    out.push(WIRE_MAGIC);
    out.push(WIRE_VERSION);
    out.push(MSG_SYNC_REQ);
    out.extend_from_slice(&requester_cid.to_le_bytes());
    out.extend_from_slice(&rlen.to_le_bytes());
    out.extend_from_slice(&rb[..usize::from(rlen)]);
    out
}

pub(super) fn encode_sync_history(orig_cid: i32, room_name: &str, payload: &[u8]) -> Vec<u8> {
    let rb = room_name.as_bytes();
    let rlen = rb.len().min(u16::MAX as usize) as u16;
    let mut out = Vec::with_capacity(9 + usize::from(rlen) + payload.len());
    out.push(WIRE_MAGIC);
    out.push(WIRE_VERSION);
    out.push(MSG_SYNC_HISTORY);
    out.extend_from_slice(&orig_cid.to_le_bytes());
    out.extend_from_slice(&rlen.to_le_bytes());
    out.extend_from_slice(&rb[..usize::from(rlen)]);
    out.extend_from_slice(payload);
    out
}

pub(super) fn encode_sync_done(room_time_ms: u64, room_name: &str) -> Vec<u8> {
    let rb = room_name.as_bytes();
    let rlen = rb.len().min(u16::MAX as usize) as u16;
    let mut out = Vec::with_capacity(13 + usize::from(rlen));
    out.push(WIRE_MAGIC);
    out.push(WIRE_VERSION);
    out.push(MSG_SYNC_DONE);
    out.extend_from_slice(&room_time_ms.to_le_bytes());
    out.extend_from_slice(&rlen.to_le_bytes());
    out.extend_from_slice(&rb[..usize::from(rlen)]);
    out
}

pub(super) enum WireKind<'a> {
    Persistence {
        sender_cid: i32,
        reliable: bool,
        payload: &'a [u8],
    },
    Rpc {
        sender_cid: i32,
        reliable: bool,
        payload: &'a [u8],
    },
    SyncReq {
        _requester_cid: i32,
    },
    SyncHistory {
        orig_cid: i32,
        payload: &'a [u8],
    },
    SyncDone {
        room_time_ms: u64,
    },
}

pub(super) struct WireFrame<'a> {
    pub(super) room_name: &'a str,
    pub(super) kind: WireKind<'a>,
}

pub(super) fn decode_wire(raw: &[u8]) -> Option<WireFrame<'_>> {
    if raw.len() < 9 || raw[0] != WIRE_MAGIC || raw[1] != WIRE_VERSION {
        return None;
    }
    let msg_type = raw[2];
    match msg_type {
        MSG_PERSISTENCE | MSG_RPC => {
            if raw.len() < 10 {
                return None;
            }
            let sender_cid = i32::from_le_bytes(raw[3..7].try_into().ok()?);
            let reliable = raw[7] != 0;
            let rlen = usize::from(u16::from_le_bytes(raw[8..10].try_into().ok()?));
            let room_end = 10usize.checked_add(rlen)?;
            if raw.len() < room_end {
                return None;
            }
            let room_name = std::str::from_utf8(&raw[10..room_end]).ok()?;
            let payload = &raw[room_end..];
            if payload.len() > MAX_MSG_BYTES {
                return None;
            }
            let kind = if msg_type == MSG_PERSISTENCE {
                WireKind::Persistence {
                    sender_cid,
                    reliable,
                    payload,
                }
            } else {
                WireKind::Rpc {
                    sender_cid,
                    reliable,
                    payload,
                }
            };
            Some(WireFrame { room_name, kind })
        }
        MSG_SYNC_REQ => {
            let requester_cid = i32::from_le_bytes(raw[3..7].try_into().ok()?);
            let rlen = usize::from(u16::from_le_bytes(raw[7..9].try_into().ok()?));
            let room_end = 9usize.checked_add(rlen)?;
            if raw.len() < room_end {
                return None;
            }
            let room_name = std::str::from_utf8(&raw[9..room_end]).ok()?;
            Some(WireFrame {
                room_name,
                kind: WireKind::SyncReq {
                    _requester_cid: requester_cid,
                },
            })
        }
        MSG_SYNC_HISTORY => {
            let orig_cid = i32::from_le_bytes(raw[3..7].try_into().ok()?);
            let rlen = usize::from(u16::from_le_bytes(raw[7..9].try_into().ok()?));
            let room_end = 9usize.checked_add(rlen)?;
            if raw.len() < room_end {
                return None;
            }
            let room_name = std::str::from_utf8(&raw[9..room_end]).ok()?;
            let payload = &raw[room_end..];
            if payload.len() > MAX_MSG_BYTES {
                return None;
            }
            Some(WireFrame {
                room_name,
                kind: WireKind::SyncHistory { orig_cid, payload },
            })
        }
        MSG_SYNC_DONE => {
            if raw.len() < 13 {
                return None;
            }
            let room_time_ms = u64::from_le_bytes(raw[3..11].try_into().ok()?);
            let rlen = usize::from(u16::from_le_bytes(raw[11..13].try_into().ok()?));
            let room_end = 13usize.checked_add(rlen)?;
            if raw.len() < room_end {
                return None;
            }
            let room_name = std::str::from_utf8(&raw[13..room_end]).ok()?;
            Some(WireFrame {
                room_name,
                kind: WireKind::SyncDone { room_time_ms },
            })
        }
        _ => None,
    }
}
