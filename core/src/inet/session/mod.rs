//! Tunnel session subsystem:
//! - [`packet`]: wire constants, packet/frame codecs, `ActBuf`, `TxBatch`, and socket `Ctx`.
//! - [`state_machine`]: pure, lock-free per-session protocol state machine (`Session`,
//!   `Handshake`, `BridgeState`, `SessionTx`, and frame/tick/packet transitions).
//! - [`registry`]: concurrent `SessionSlot` / `SessionRegistry` lifecycle driver enforcing
//!   the lock order (`Shared::sessions` -> `SessionSlot::inner` -> `Shared::alt_sessions` leaf lock).

mod packet;
mod registry;
mod state_machine;
#[cfg(test)]
mod tests;

pub(super) use packet::{
    ADVERT_EVERY, Act, ActBuf, CONFIRM_AD, COOKIE_LEN, Ctx, F_ACK, F_ADDRS6, F_DGRAM, F_PING,
    F_PONG, F_SEG, HEAD, MAGIC, Mode, PROTO, PeerInfo, T_CONFIRM, T_COOKIE, T_DATA, T_INIT,
    TxBatch, head, usable_v6,
};
#[cfg(test)]
pub(super) use packet::{MAX_ALT, addrs6_frame};
pub(super) use registry::{
    SessionSlot, on_packet_into, on_packet_relayed_into, tick_sessions_into,
};
#[cfg(test)]
pub(super) use state_machine::frames;
pub(super) use state_machine::{BridgeState, Session};
