//! Canonical shared value types exchanged across the host capability bridge.

use std::time::Duration;

use peerparty_protocol::catalog;

pub use crate::util::http::{HttpResponse, Request};

/// Timeouts for an outbound HTTPS pass-through request.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    /// TCP/TLS connect timeout.
    pub connect: Duration,
    /// Response read timeout after sending the request.
    pub answer: Duration,
}

/// Structured error returned by host outbound HTTPS pass-through RPCs (`HttpsHost::pass_on`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostRpcError {
    /// No host capability implementation has been registered yet.
    #[error("host not registered")]
    HostNotRegistered,
    /// The active host is a no-op stub that does not perform outbound RPCs.
    #[error("noop host")]
    NoopHost,
    /// The underlying outbound HTTPS pass-through request failed.
    #[error("{0}")]
    Transport(String),
}

/// How a front end handles an invite it is delivering to the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteDecision {
    /// Accept it at once: "received" (where the SDK has it), then "accepted".
    Auto,
    /// Only tell the game it arrived; the player answers in the overlay.
    Ask,
    /// The player accepted it in the overlay: "accepted" only (the game already heard
    /// it arrive).
    Forced,
}

impl InviteDecision {
    /// Whether the game hears "received" (it hasn't yet).
    pub fn received(self) -> bool {
        self != InviteDecision::Forced
    }

    /// Whether the game hears "accepted".
    pub fn accept(self) -> bool {
        self != InviteDecision::Ask
    }
}

/// Network / SDK front ends registered with the shared LAN event bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Front {
    /// Epic Online Services front end.
    Eos,
    /// Steamworks API front end.
    Steam,
    /// PlayFab Party (party.rs), drained from the game's Party polling.
    Party,
    /// The local PlayFab service's matchmaker (playfab/api.rs), drained from its own thread.
    PlayFab,
    /// PlayFab Lobby & Matchmaking (pfmp.rs), drained from the game's lobby polling.
    PfLobby,
    /// GOG Galaxy (galaxy.rs), drained from the game's ProcessData.
    Galaxy,
    /// Unity Gaming Services' Lobby and Relay (ugs/), drained from their own thread.
    Ugs,
    /// RallyHere's sessions (rallyhere/session.rs), drained from their own thread.
    RallyHere,
    /// Nakama realtime matches, parties, and status (nakama/rt.rs), drained from their own thread.
    Nakama,
    /// AccelByte Gaming Services sessions, parties, and lobby notifications (accelbyte/), drained from their own thread.
    AccelByte,
    /// Prism Ray Online Services (PROS / Hydra) sessions, parties, and push notifications (pros/), drained from their own thread.
    Pros,
    /// coherence 2.0 Cloud lobbies, rooms, worlds, and Replication Server relay (coherence/), drained from their own thread.
    Coherence,
    /// LootLocker Game API stand-in (lootlocker/).
    LootLocker,
    /// Beamable Cloud REST, lobbies, matchmaking, parties, and WebSocket notifications (beamable/), drained from their own thread.
    Beamable,
    /// Normcore Matcher WebSocket, Quickmatch, and LAN room coordination (normcore/), drained from their own thread.
    Normcore,
    /// Colyseus HTTP matchmaker and WebSocket room relay (colyseus/), drained from their own thread.
    Colyseus,
    /// Pragma backend stand-in.
    Pragma,
    /// brainCloud /dispatcherv2 and RTT WebSocket stand-in (braincloud/), drained from its own thread.
    BrainCloud,
    /// WB Games Hydra REST, Realtime WebSocket, and UDP rollback stand-in (hydra/).
    Hydra,
    /// Bethesda.net REST and Notification WebSocket stand-in (bethesda/).
    Bethesda,
    /// Vivox voice chat (vivox.rs), drained from the game's message polling.
    Vivox,
    /// ODIN Voice (4Players) native C SDK stand-in (odin/), drained from its pump thread.
    Odin,
    /// Agora RTC (Iris C API) local LAN voice stand-in (agora/), drained from its pump thread.
    Agora,
    /// Games for Windows Live (gfwl/).
    Gfwl,
    /// Gearbox SHiFT (shift/), drained from its HTTP/XMPP handlers.
    Shift,
    /// EA Blaze / DirtySDK (blaze/), drained from its Fire2/TDF RPC pump.
    Blaze,
    /// Ubisoft Connect / Quazal / Storm (ubisoft/), drained from its LAN pump.
    Ubisoft,
    /// GameSpy QR2/Master/GPCM/NatNeg (gamespy/), drained from its LAN pump.
    GameSpy,
    /// Xbox Live MPSD sessions & RTA (xboxlive/), drained from its own thread.
    XboxLive,
    /// Discord Game SDK (discord/), drained from the game's RunCallbacks.
    Discord,
}

impl Front {
    /// All front ends in canonical registration order.
    pub const ALL: [Front; 30] = [
        Front::Eos,
        Front::Steam,
        Front::Party,
        Front::PlayFab,
        Front::PfLobby,
        Front::Galaxy,
        Front::Ugs,
        Front::RallyHere,
        Front::Nakama,
        Front::AccelByte,
        Front::Pros,
        Front::Coherence,
        Front::LootLocker,
        Front::Beamable,
        Front::Normcore,
        Front::Colyseus,
        Front::Pragma,
        Front::BrainCloud,
        Front::Hydra,
        Front::Bethesda,
        Front::Vivox,
        Front::Odin,
        Front::Agora,
        Front::Gfwl,
        Front::Shift,
        Front::Blaze,
        Front::Ubisoft,
        Front::GameSpy,
        Front::XboxLive,
        Front::Discord,
    ];

    /// Its name in the overlay state's `sdks` and in the catalog (`catalog::FRONTS`).
    pub fn name(self) -> &'static str {
        match self {
            Front::Eos => "Eos",
            Front::Steam => "Steam",
            Front::Party => "Party",
            Front::PlayFab => "PlayFab",
            Front::PfLobby => "PfLobby",
            Front::Galaxy => "Galaxy",
            Front::Ugs => "Ugs",
            Front::RallyHere => "RallyHere",
            Front::Nakama => "Nakama",
            Front::AccelByte => "AccelByte",
            Front::Pros => "Pros",
            Front::Coherence => "Coherence",
            Front::LootLocker => "LootLocker",
            Front::Beamable => "Beamable",
            Front::Normcore => "Normcore",
            Front::Colyseus => "Colyseus",
            Front::Pragma => "Pragma",
            Front::BrainCloud => "BrainCloud",
            Front::Hydra => "Hydra",
            Front::Bethesda => "Bethesda",
            Front::Vivox => "Vivox",
            Front::Odin => "Odin",
            Front::Agora => "Agora",
            Front::Gfwl => "Gfwl",
            Front::Shift => "Shift",
            Front::Blaze => "Blaze",
            Front::Ubisoft => "Ubisoft",
            Front::GameSpy => "GameSpy",
            Front::XboxLive => "XboxLive",
            Front::Discord => "Discord",
        }
    }

    fn entry(self) -> &'static catalog::FrontEntry {
        // Every front end is in the catalog (verified by unit tests).
        #[expect(
            clippy::expect_used,
            reason = "every Front variant is registered in catalog::FRONTS"
        )]
        catalog::front(self.name()).expect("a front end the catalog knows")
    }

    /// The service's name, for the overlay.
    pub fn label(self) -> &'static str {
        self.entry().label
    }

    /// Whether invites travel through its lobbies.
    pub fn carries_invites(self) -> bool {
        self.entry().invite_carrier
    }
}
