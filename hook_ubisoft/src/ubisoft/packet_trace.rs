//! `PEERPARTY_UBISOFT_TRACE=1`: each datagram the Quazal servers get, so that one they do not
//! understand shows too (the RMC trace has only what was decoded).

use super::prudp::PrudpPacket;
use super::rmc::RmcRequest;

/// Logs a datagram's size, first bytes (its header) and what became of it.
pub(super) fn datagram(is_auth: bool, data: &[u8], replies: usize) {
    if crate::config::HookConfig::global().log.ubisoft_trace {
        crate::log!("{}", line(is_auth, data, replies));
    }
}

fn line(is_auth: bool, data: &[u8], replies: usize) -> String {
    let head: String = data.iter().take(16).map(|b| format!("{b:02x}")).collect();
    let read = match PrudpPacket::parse(data) {
        Some(p) => format!("{:?} type {} flags {:#x}", p.version, p.pkt_type, p.flags),
        None => "not a PRUDP packet it reads".to_string(),
    };
    format!(
        "ubisoft quazal {} got {} bytes {head}: {read}, {replies} replies",
        if is_auth { "auth" } else { "secure" },
        data.len()
    )
}

/// Logs a request of a classic game and its answer, by their sizes: they hold the player's
/// name, a password at login, and addresses.
pub(super) fn request(req: &RmcRequest, answer: &[u8]) {
    if crate::config::HookConfig::global().log.ubisoft_trace {
        crate::log!(
            "ubisoft classic proto=0x{:02x} method={} call={}: {} bytes -> {} bytes",
            req.protocol_id,
            req.method_id,
            req.call_id,
            req.params.len(),
            answer.len()
        );
    }
}
