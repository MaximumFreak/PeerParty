//! Shared bounded fan-out queue for `Front::Discord` LAN events.
//!
//! Both the Discord Game SDK (`discord_game_sdk.dll`) and the Discord Social SDK
//! (`discord_partner_sdk.dll`) may be loaded in the same process. Calling
//! `net::take(Front::Discord)` directly from each pump would let whichever SDK
//! pumps first steal events from the other. This module drains the shared host
//! queue once and fans events out to every active consumer with a per-consumer
//! bound so memory stays capped if only one SDK keeps pumping.

use std::collections::VecDeque;

use peerparty_core::Event;
use peerparty_core::sync::traced::Mutex;

use crate::net::{self, Front};

/// Maximum events retained in a single consumer's backlog before oldest entries are dropped.
pub(crate) const MAX_EVENTS_PER_CONSUMER: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Consumer {
    Core,
    Social,
}

#[derive(Default)]
pub(crate) struct EventFanout {
    core_active: bool,
    social_active: bool,
    core_queue: VecDeque<Event>,
    social_queue: VecDeque<Event>,
}

impl EventFanout {
    pub(crate) fn register(&mut self, consumer: Consumer) {
        match consumer {
            Consumer::Core => self.core_active = true,
            Consumer::Social => self.social_active = true,
        }
    }

    pub(crate) fn take_with(
        &mut self,
        consumer: Consumer,
        source: impl FnOnce() -> Vec<Event>,
    ) -> Vec<Event> {
        self.register(consumer);
        let incoming = source();

        let (other_active, other_queue, self_queue) = match consumer {
            Consumer::Core => (
                self.social_active,
                &mut self.social_queue,
                &mut self.core_queue,
            ),
            Consumer::Social => (
                self.core_active,
                &mut self.core_queue,
                &mut self.social_queue,
            ),
        };

        if other_active && !incoming.is_empty() {
            for ev in &incoming {
                while other_queue.len() >= MAX_EVENTS_PER_CONSUMER {
                    other_queue.pop_front();
                }
                other_queue.push_back(ev.clone());
            }
        }

        if self_queue.is_empty() {
            return incoming;
        }
        let mut out = Vec::with_capacity(self_queue.len() + incoming.len());
        out.extend(self_queue.drain(..));
        out.extend(incoming);
        out
    }
}

static FANOUT: Mutex<EventFanout> = Mutex::new(
    "discord.events",
    EventFanout {
        core_active: false,
        social_active: false,
        core_queue: VecDeque::new(),
        social_queue: VecDeque::new(),
    },
);

/// Marks `consumer` as active so future events drained by the other SDK are buffered for it.
pub(crate) fn register(consumer: Consumer) {
    let mut fanout = FANOUT.lock();
    fanout.register(consumer);
}

/// Drains `Front::Discord` once, fans new events out to any other active consumer,
/// and returns all pending events for `consumer` in FIFO order.
pub(crate) fn take(consumer: Consumer) -> Vec<Event> {
    let mut fanout = FANOUT.lock();
    fanout.take_with(consumer, || net::take(Front::Discord))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_core::PeerId;

    #[test]
    fn fanout_delivers_to_both_consumers_without_stealing() {
        let mut fanout = EventFanout::default();
        fanout.register(Consumer::Core);
        fanout.register(Consumer::Social);

        let p1 = PeerId::random();
        let p2 = PeerId::random();
        let mut source_queue = vec![Event::PeerJoined(p1), Event::PeerLeft(p2)];

        // Core pumps first and drains the underlying source.
        let core_events = fanout.take_with(Consumer::Core, || std::mem::take(&mut source_queue));
        assert_eq!(core_events.len(), 2);
        assert!(matches!(core_events[0], Event::PeerJoined(p) if p == p1));
        assert!(matches!(core_events[1], Event::PeerLeft(p) if p == p2));

        // Social pumps later with an empty underlying source and still receives both events.
        let social_events = fanout.take_with(Consumer::Social, Vec::new);
        assert_eq!(social_events.len(), 2);
        assert!(matches!(social_events[0], Event::PeerJoined(p) if p == p1));
        assert!(matches!(social_events[1], Event::PeerLeft(p) if p == p2));

        // Pumping again yields nothing.
        assert!(fanout.take_with(Consumer::Core, Vec::new).is_empty());
        assert!(fanout.take_with(Consumer::Social, Vec::new).is_empty());
    }

    #[test]
    fn fanout_does_not_buffer_for_inactive_consumer() {
        let mut fanout = EventFanout::default();
        fanout.register(Consumer::Core);

        let p1 = PeerId::random();
        let core_events = fanout.take_with(Consumer::Core, || vec![Event::PeerJoined(p1)]);
        assert_eq!(core_events.len(), 1);
        assert!(fanout.social_queue.is_empty());
    }

    #[test]
    fn fanout_caps_backlog_for_idle_consumer() {
        let mut fanout = EventFanout::default();
        fanout.register(Consumer::Core);
        fanout.register(Consumer::Social);

        let total = MAX_EVENTS_PER_CONSUMER + 5;
        let incoming: Vec<Event> = (0..total)
            .map(|_| Event::PeerJoined(PeerId::random()))
            .collect();
        let _ = fanout.take_with(Consumer::Core, || incoming);

        let social_events = fanout.take_with(Consumer::Social, Vec::new);
        assert_eq!(social_events.len(), MAX_EVENTS_PER_CONSUMER);
    }

    #[test]
    fn take_with_handles_empty_and_non_empty_queue_combinations() {
        let mut fanout = EventFanout::default();
        let p1 = PeerId::random();
        let p2 = PeerId::random();
        let p3 = PeerId::random();

        // 1. Empty queue + empty incoming.
        assert!(fanout.take_with(Consumer::Core, Vec::new).is_empty());

        // 2. Empty queue + non-empty incoming.
        let got = fanout.take_with(Consumer::Core, || vec![Event::PeerJoined(p1)]);
        assert_eq!(got.len(), 1);
        assert!(matches!(got[0], Event::PeerJoined(p) if p == p1));

        // 3. Non-empty queue + empty incoming.
        fanout.core_queue.push_back(Event::PeerJoined(p2));
        let got = fanout.take_with(Consumer::Core, Vec::new);
        assert_eq!(got.len(), 1);
        assert!(matches!(got[0], Event::PeerJoined(p) if p == p2));
        assert!(fanout.core_queue.is_empty());

        // 4. Non-empty queue + non-empty incoming preserves exact FIFO order.
        fanout.core_queue.push_back(Event::PeerJoined(p1));
        fanout.core_queue.push_back(Event::PeerLeft(p2));
        let got = fanout.take_with(Consumer::Core, || vec![Event::PeerJoined(p3)]);
        assert_eq!(got.len(), 3);
        assert!(matches!(got[0], Event::PeerJoined(p) if p == p1));
        assert!(matches!(got[1], Event::PeerLeft(p) if p == p2));
        assert!(matches!(got[2], Event::PeerJoined(p) if p == p3));
        assert!(fanout.core_queue.is_empty());
    }
}
