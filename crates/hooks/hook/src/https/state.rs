//! Consolidated runtime state for the local HTTPS/HTTP stand-in server.
//!
//! Leaf module: sibling modules depend downward on `super::state::STATE` rather
//! than upward on `super::STATE`.

use peerparty_core::sync::{Condvar, traced::Mutex};
use std::net::Ipv4Addr;
use std::sync::OnceLock;

/// Connections served at once: only this process's game connects, a few at a time;
/// one more than this waits to be accepted until one ends.
pub(super) const MAX_CONNECTIONS: usize = 64;

/// Consolidated runtime state for the local HTTPS/HTTP stand-in server.
///
/// Lock discipline:
/// - `open_connections` is a leaf mutex paired with `conn_slot_cv` to bound concurrent
///   connection handler threads without sleep polling; never hold it across I/O or thread spawn.
pub(super) struct HttpsState {
    pub(super) server: OnceLock<Option<Ipv4Addr>>,
    pub(super) open_connections: Mutex<usize>,
    conn_slot_cv: Condvar,
}

impl HttpsState {
    pub(super) const fn new() -> Self {
        Self {
            server: OnceLock::new(),
            open_connections: Mutex::new("https.open_connections", 0),
            conn_slot_cv: Condvar::new(),
        }
    }

    pub(super) fn acquire_connection_slot(&self, max: usize) {
        let mut open = self.open_connections.lock();
        while *open >= max {
            open = open.wait(&self.conn_slot_cv);
        }
        *open += 1;
    }

    pub(super) fn release_connection_slot(&self) {
        let mut open = self.open_connections.lock();
        *open = open.saturating_sub(1);
        self.conn_slot_cv.notify_one();
    }
}

pub(super) static STATE: HttpsState = HttpsState::new();
