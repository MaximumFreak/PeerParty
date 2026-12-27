use super::*;

/// What the engine reads from the environment, in one place (`Options::from_env`, and
/// `internet_wanted` / `Lan::start` for what isn't set otherwise). The launcher's settings
/// arrive this way.
pub(super) struct Env;

impl Env {
    /// `PEERPARTY_INTERNET`: internet play starts switched on unless it's 0/off/false/no
    /// (the launcher's "Internet play" switch). A room code or public sessions still has
    /// to be set for there to be anything to switch.
    pub(super) fn internet() -> bool {
        crate::env_var(crate::env::INTERNET)
            .is_none_or(|v| crate::env::parse_bool(&v) != Some(false))
    }

    /// `PEERPARTY_PUBLIC_VOICE`: voice with public players is off unless it's set, and to
    /// something other than 0/off/false/no. A microphone isn't opened to strangers by a
    /// variable that's missing.
    pub(super) fn public_voice() -> bool {
        crate::env_var(crate::env::PUBLIC_VOICE)
            .is_some_and(|v| crate::env::parse_bool(&v) != Some(false))
    }

    /// `PEERPARTY_LAN_DISCOVERY=0`: no beacons or same-PC board.
    pub(super) fn lan_discovery() -> bool {
        crate::env_var(crate::env::LAN_DISCOVERY).as_deref() != Some("0")
    }

    /// `PEERPARTY_PEERS`: extra beacon targets ("host[:port]", comma-separated).
    pub(super) fn peers() -> Vec<SocketAddr> {
        crate::env_var(crate::env::PEERS)
            .map(|v| crate::env_list(&v))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| {
                s.parse::<SocketAddr>()
                    .ok()
                    .or_else(|| format!("{s}:{}", mesh::DISCOVERY_PORT).parse().ok())
            })
            .collect()
    }
}

/// Tries, and the wait between them, for a fixed internet port still held as internet
/// play is switched on again (see `Lan::internet_up`).
pub(super) const RETRY_PORT: (u32, Duration) = (20, Duration::from_millis(50));

/// The switch flipped before the engine started (0: not flipped, 1: on, 2: off).
static INTERNET_CHOICE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether `Lan::global` starts with internet play on: the switch if it was flipped
/// before the engine started (`choose_internet`), otherwise `PEERPARTY_INTERNET`.
pub fn internet_wanted() -> bool {
    match INTERNET_CHOICE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => Env::internet(),
    }
}

/// Flips the internet switch for an engine `Lan::global` hasn't started yet (a running
/// one takes `set_internet`).
pub fn choose_internet(on: bool) {
    INTERNET_CHOICE.store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// Intervals a test shortens. Unset fields keep the production values (5s handshake,
/// 15s between LAN upgrades, 10s before a quiet session is replaced).
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct TestIntervals {
    /// Optional override for the mesh handshake timeout.
    pub handshake: Option<Duration>,
    /// Optional override for the LAN upgrade retry interval.
    pub lan_upgrade_every: Option<Duration>,
    /// Optional override for quiet session replacement delay.
    pub replace_quiet: Option<Duration>,
    /// LINK_GRACE (zero: a peer whose connection drops leaves at once).
    pub link_grace: Option<Duration>,
    /// Some(false): no connections through other players (`relay`), started or carried.
    pub relay: Option<bool>,
}

impl TestIntervals {
    /// Production defaults (no overrides).
    pub const NONE: Self = Self {
        handshake: None,
        lan_upgrade_every: None,
        replace_quiet: None,
        link_grace: None,
        relay: None,
    };
}

impl Default for TestIntervals {
    fn default() -> Self {
        Self::NONE
    }
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    static TEST_INTERVALS: std::cell::Cell<TestIntervals> = const { std::cell::Cell::new(TestIntervals::NONE) };
}

/// Engines `Lan::start` creates on this thread use `intervals` until the guard drops.
/// Other threads, and this thread after the drop, keep the production intervals.
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub struct TestTiming {
    prev: TestIntervals,
}

#[cfg(any(test, feature = "test-util"))]
impl TestTiming {
    /// Installs `intervals` as the test timing overrides for the current thread.
    pub fn install(intervals: TestIntervals) -> Self {
        Self {
            prev: TEST_INTERVALS.with(|c| c.replace(intervals)),
        }
    }
}

#[cfg(any(test, feature = "test-util"))]
impl Drop for TestTiming {
    fn drop(&mut self) {
        let prev = self.prev;
        TEST_INTERVALS.with(|c| c.set(prev));
    }
}

#[cfg(any(test, feature = "test-util"))]
pub(super) fn test_intervals() -> TestIntervals {
    TEST_INTERVALS.with(|c| c.get())
}

/// Release builds: always the production intervals.
#[cfg(not(any(test, feature = "test-util")))]
pub(super) fn test_intervals() -> TestIntervals {
    TestIntervals::NONE
}

pub(super) fn apply_test_intervals(cfg: &mut inet::Config, intervals: TestIntervals) {
    if let Some(q) = intervals.replace_quiet {
        cfg.replace_quiet = q;
    }
}

/// Configuration used to start a [`Lan`] engine instance.
pub struct Options {
    /// Peers only meet peers with the same game key (`"eos:<product id>"`).
    pub game: String,
    /// Identity and slot lock claimed by this process.
    pub identity: Identity,
    /// UDP port used for LAN discovery beacons.
    pub discovery_port: u16,
    /// Extra unicast beacon targets for networks broadcast doesn't cross.
    pub extra_targets: Vec<SocketAddr>,
    /// Logging callback for engine diagnostics.
    pub log: fn(&str),
    /// Internet play (a room code): off with `None`.
    pub internet: Option<inet::Config>,
    /// Public sessions (`inet::Config::public`): off with `None`.
    pub public: Option<inet::Config>,
    /// LAN beacons and the same-PC board (on, normally).
    pub lan_discovery: bool,
    /// Voice and party chat with public players to begin with (`Lan::set_public_voice`
    /// changes it); `None`: as `PEERPARTY_PUBLIC_VOICE` says (off unless it's set).
    pub public_voice: Option<bool>,
}

impl Options {
    /// Everything from the environment (`PEERPARTY_PEERS`, `PEERPARTY_ROOM` and the other
    /// internet settings, `PEERPARTY_PUBLIC*`, `PEERPARTY_LAN_DISCOVERY`,
    /// `PEERPARTY_PUBLIC_VOICE`), as `Lan::global` starts with. A room code or public
    /// setting that doesn't read is logged and left off.
    pub fn from_env(game: &str, identity: Identity, log: fn(&str)) -> Options {
        Options {
            game: game.into(),
            identity,
            discovery_port: mesh::DISCOVERY_PORT,
            extra_targets: Env::peers(),
            log,
            internet: inet::Config::from_env().unwrap_or_else(|e| {
                log(&format!("inet off: {e}"));
                None
            }),
            public: inet::Config::public_from_env().unwrap_or_else(|e| {
                log(&format!("public sessions off: {e}"));
                None
            }),
            lan_discovery: Env::lan_discovery(),
            public_voice: Some(Env::public_voice()),
        }
    }
}
