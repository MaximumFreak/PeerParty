//! Bounded one-shot search waiter hub for Colyseus LAN room discovery.

use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::Lobby;

use crate::util::baas::{SearchHub, SearchWaiter};

const MAX_PENDING_SEARCHES: usize = 64;
const MAX_EARLY_SEARCHES: usize = 32;
const EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);

fn hub() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| {
        SearchHub::with_limits(
            "colyseus.ws.search",
            MAX_PENDING_SEARCHES,
            MAX_EARLY_SEARCHES,
            EARLY_SEARCH_TTL,
        )
    })
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    hub().register(search_id)
}

/// Completes any waiter registered for `search_id` with `results`.
pub fn complete_search(search_id: u64, results: Vec<Lobby>) {
    hub().complete(search_id, results);
}
