//! Steamworks GNS ABI structs (`Identity`, `IpAddr`, `ConnInfo`, `Message`, `ConfigValue`)
//! and identity/IP conversion helpers.

use peerparty_core::PeerId;

use crate::steam::lan::peer_of;

pub(in crate::steam) const IDENTITY_STEAMID: i32 = 16;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Identity {
    pub(super) kind: i32,
    pub(super) size: i32,
    pub(super) data: [u8; 128],
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct IpAddr {
    pub(super) ipv6: [u8; 16],
    pub(super) port: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ConnInfo {
    pub(super) identity: Identity,
    pub(super) user_data: i64,
    pub(super) listen: u32,
    pub(super) addr: IpAddr,
    pub(super) pad: u16,
    pub(super) pop_remote: u32,
    pub(super) pop_relay: u32,
    pub(super) state: i32,
    pub(super) end_reason: i32,
    pub(super) end_debug: [u8; 128],
    pub(super) description: [u8; 128],
    pub(super) flags: i32,
    pub(super) reserved: [u32; 63],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(in crate::steam) struct StatusChanged {
    pub(super) conn: u32,
    pub(super) info: ConnInfo,
    pub(super) old: i32,
}

#[repr(C)]
pub struct RealTimeStatus {
    pub(super) state: i32,
    pub(super) ping: i32,
    pub(super) quality_local: f32,
    pub(super) quality_remote: f32,
    pub(super) out_packets: f32,
    pub(super) out_bytes: f32,
    pub(super) in_packets: f32,
    pub(super) in_bytes: f32,
    pub(super) send_rate: i32,
    pub(super) pending_unreliable: i32,
    pub(super) pending_reliable: i32,
    pub(super) sent_unacked: i32,
    pub(super) queue_time: i64,
    pub(super) max_jitter: i32,
    pub(super) reserved: [u32; 15],
}

/// Steam's SteamNetworkingMessage_t.
#[repr(C)]
pub struct Message {
    pub(super) data: *mut u8,
    pub(super) size: i32,
    pub(super) conn: u32,
    pub(super) identity: Identity,
    pub(super) conn_user_data: i64,
    pub(super) time: i64,
    pub(super) number: i64,
    pub(super) free_data: Option<unsafe extern "C" fn(*mut Message)>,
    pub(super) release: Option<unsafe extern "C" fn(*mut Message)>,
    pub(super) channel: i32,
    pub(super) flags: i32,
    pub(super) user_data: i64,
    pub(super) lane: u16,
    pub(super) pad: u16,
}

/// SteamNetworkingConfigValue_t. The value is a union with an int64 in it, so it's 8
/// bytes on x86 too; a pointer sits in its low half.
#[repr(C)]
#[derive(Clone, Copy)]
pub(in crate::steam) struct ConfigValue {
    pub(super) value: i32,
    pub(super) kind: i32,
    pub(super) data: u64,
}

pub(in crate::steam) fn steam_identity(id: u64) -> Identity {
    let mut data = [0u8; 128];
    data[..8].copy_from_slice(&id.to_le_bytes());
    Identity {
        kind: IDENTITY_STEAMID,
        size: 8,
        data,
    }
}

/// # Safety
/// If `p` is non-null, it must point to a valid, readable `Identity` for the duration of the call.
pub(in crate::steam) unsafe fn identity_steam_id(p: *const Identity) -> Option<u64> {
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` is non-null and the caller guarantees it points to a readable `Identity`.
    let i = unsafe { std::ptr::read_unaligned(p) };
    let (&first8, _) = i.data.split_first_chunk::<8>()?;
    (i.kind == IDENTITY_STEAMID).then_some(u64::from_le_bytes(first8))
}

/// # Safety
/// If `p` is non-null, it must point to a valid, readable `Identity` for the duration of the call.
pub(in crate::steam) unsafe fn peer_of_identity(p: *const Identity) -> Option<PeerId> {
    // SAFETY: Caller guarantees `p`, if non-null, points to a valid `Identity`.
    peer_of(unsafe { identity_steam_id(p) }?)
}

pub(in crate::steam) fn ip_addr(ip: Option<std::net::IpAddr>, port: u16) -> IpAddr {
    let mut a = IpAddr {
        port,
        ..Default::default()
    };
    match ip {
        Some(std::net::IpAddr::V4(v4)) => {
            a.ipv6[10] = 0xff;
            a.ipv6[11] = 0xff;
            a.ipv6[12..].copy_from_slice(&v4.octets());
        }
        Some(std::net::IpAddr::V6(v6)) => a.ipv6 = v6.octets(),
        None => {}
    }
    a
}

pub(in crate::steam) fn ipv4_of(a: &IpAddr) -> Option<std::net::Ipv4Addr> {
    let b = a.ipv6;
    (b[..10].iter().all(|x| *x == 0) && b[10] == 0xff && b[11] == 0xff)
        .then(|| std::net::Ipv4Addr::new(b[12], b[13], b[14], b[15]))
}

pub(super) fn status_of(state: i32) -> RealTimeStatus {
    RealTimeStatus {
        state,
        ping: 1,
        quality_local: 1.0,
        quality_remote: 1.0,
        out_packets: 0.0,
        out_bytes: 0.0,
        in_packets: 0.0,
        in_bytes: 0.0,
        send_rate: 100_000_000,
        pending_unreliable: 0,
        pending_reliable: 0,
        sent_unacked: 0,
        queue_time: 0,
        max_jitter: 0,
        reserved: [0; 15],
    }
}
