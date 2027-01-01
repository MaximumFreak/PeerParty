use super::*;

/// Room topology for a Fusion session: unassigned until the first peer joins, then
/// either Client-Server (with an active, migrating, or departed host) or Shared mode.
#[derive(Default)]
pub(super) enum RoomTopology {
    #[default]
    Unassigned,
    /// Client-server room with an active host actor.
    Host(i32),
    /// Host left with a stored snapshot and remaining clients: `new_host` was sent
    /// `HostMigration(Server)` + `Snapshot(Data)` and other clients received
    /// `HostMigration(Client)`. Promotes to `Host(new_host)` when `new_host` joins as server.
    Migrating { new_host: i32 },
    /// The host's actor once it left without host migration: no other peer may claim to
    /// be its host; the same actor coming back (a rejoin within PlayerTTL) may.
    HostLeft(i32),
    /// Shared mode: PeerParty's Fusion server, spawned lazily from the first relayed packet on.
    Shared { server: Option<Box<SharedServer>> },
}

impl RoomTopology {
    pub(super) fn host(&self) -> Option<i32> {
        match *self {
            RoomTopology::Host(h) => Some(h),
            _ => None,
        }
    }

    pub(super) fn is_shared(&self) -> bool {
        matches!(self, RoomTopology::Shared { .. })
    }

    pub(super) fn shared_server(&self) -> Option<&SharedServer> {
        match self {
            RoomTopology::Shared { server } => server.as_deref(),
            _ => None,
        }
    }

    pub(super) fn shared_server_mut(&mut self) -> Option<&mut SharedServer> {
        match self {
            RoomTopology::Shared { server } => server.as_deref_mut(),
            _ => None,
        }
    }
}

/// The Shared server for the session's Fusion version.
pub(super) enum SharedServer {
    /// Fusion 1 and 2.0.
    Classic(super::super::shared::Server),
    /// Fusion 2.1 and later.
    V21(super::super::shared::v21::Server),
}

impl SharedServer {
    pub(super) fn reserve(&mut self, actor: i32, player: usize) {
        match self {
            SharedServer::Classic(s) => s.reserve(actor, player),
            SharedServer::V21(s) => s.reserve(actor, player),
        }
    }
    pub(super) fn packet(&mut self, actor: i32, data: &[u8], now: i64, master: i32) -> Out {
        match self {
            SharedServer::Classic(s) => s.packet(actor, data, now, master),
            SharedServer::V21(s) => s.packet(actor, data, now, master),
        }
    }
    pub(super) fn tick(&mut self, now: i64) -> Out {
        match self {
            SharedServer::Classic(s) => s.tick(now),
            SharedServer::V21(s) => s.tick(now),
        }
    }
    pub(super) fn next_tick(&self, now: i64) -> i64 {
        match self {
            SharedServer::Classic(s) => s.next_tick(now),
            SharedServer::V21(s) => s.next_tick(now),
        }
    }
    pub(super) fn players(&self) -> usize {
        match self {
            SharedServer::Classic(s) => s.players(),
            SharedServer::V21(s) => s.players(),
        }
    }
    pub(super) fn left(&mut self, actor: i32) {
        match self {
            SharedServer::Classic(s) => s.left(actor),
            SharedServer::V21(s) => s.left(actor),
        }
    }
    pub(super) fn log(&mut self) -> &mut Vec<String> {
        match self {
            SharedServer::Classic(s) => &mut s.log,
            SharedServer::V21(s) => &mut s.log,
        }
    }
}

/// The first player index the plugin gives: Fusion 2.1's plugin never gives 0 (its
/// Join confirmation checks `PlayerRef > 0`); earlier versions start at 0.
pub(super) fn first_player(v: Version) -> usize {
    if v.fusion >= (2, 1, 0) { 1 } else { 0 }
}

/// A Fusion 2 Shared session's relayed packets, whole, for finding where a client reads
/// them differently from PeerParty's server (its layout is read from Fusion's client
/// code, not documented, and a client that misreads one packet says so only in its
/// Unity log, far from the cause). `<log dir>/fusion2-<pid>-<n>.bin`: `PPFUSION1` and a
/// newline, then per packet the ms since the capture began (u32), from and to actors (i32), the
/// length (u32) and the bytes, all little-endian; it stops at 64 MB.
pub(super) struct Capture {
    pub(super) w: std::io::BufWriter<std::fs::File>,
    pub(super) start: i64,
    pub(super) bytes: u64,
}

pub(super) const CAPTURE_MAX: u64 = 64 << 20;

impl Capture {
    pub(super) fn open(now: i64, log: &mut Vec<String>) -> Option<Capture> {
        use std::io::Write;
        let cfg = &crate::config::HookConfig::global().log;
        if !cfg.photon_trace {
            return None;
        }
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = cfg.log_dir.clone()?;
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("fusion2-{}-{n}.bin", std::process::id()));
        let mut w = std::io::BufWriter::new(std::fs::File::create(&path).ok()?);
        w.write_all(b"PPFUSION1\n").ok()?;
        log.push(format!(
            "photon: Fusion 2 Shared: the session's Fusion packets go whole to {}",
            path.display()
        ));
        Some(Capture {
            w,
            start: now,
            bytes: 0,
        })
    }

    /// False once full (the capture stops).
    pub(super) fn record(&mut self, now: i64, from: i32, to: i32, data: &[u8]) -> bool {
        use std::io::Write;
        if self.bytes >= CAPTURE_MAX {
            return false;
        }
        self.bytes += 16 + data.len() as u64;
        let ms = (now - self.start).clamp(0, u32::MAX as i64) as u32;
        let mut h = [0u8; 16];
        h[0..4].copy_from_slice(&ms.to_le_bytes());
        h[4..8].copy_from_slice(&from.to_le_bytes());
        h[8..12].copy_from_slice(&to.to_le_bytes());
        h[12..16].copy_from_slice(&(data.len() as u32).to_le_bytes());
        let ok = self.w.write_all(&h).is_ok() && self.w.write_all(data).is_ok();
        ok && self.bytes < CAPTURE_MAX
    }

    pub(super) fn records(&mut self, now: i64, out: &Out, log: &mut Vec<String>) -> bool {
        use std::io::Write;
        for (to, p) in out {
            if !self.record(now, 0, *to, p) {
                let _ = self.w.flush();
                log.push("photon: Fusion 2 Shared: packet capture stopped (64 MB)".into());
                return false;
            }
        }
        let _ = self.w.flush();
        true
    }
}

/// What the plugin sends: (actor, message bytes), and lines for the log.
pub type Out = Vec<(i32, Vec<u8>)>;

/// What the Shared server takes from a session's NetworkProjectConfig.
#[derive(Debug, PartialEq)]
pub(super) struct ConfigNumbers {
    pub(super) tick_rate: u32,
    pub(super) players: usize,
    /// Fusion 2.0's TickRateSelection indexes (0 = the client rate).
    pub(super) server_index: u32,
    pub(super) client_send_index: u32,
    pub(super) server_send_index: u32,
    /// Fusion 2.1's explicit tick divisors (`Client / interval`), when present.
    pub(super) server_tick_interval: Option<u32>,
    pub(super) client_send_interval: Option<u32>,
    pub(super) server_send_interval: Option<u32>,
}

impl ConfigNumbers {
    /// Resolved `[client, client_send, server, server_send]` rates: prefers Fusion 2.1's
    /// explicit `*Interval` divisors when present, falling back to Fusion 2.0's shift indexes.
    pub(super) fn resolve_rates(&self) -> [u32; 4] {
        let fallback = super::super::shared::resolve_rates(
            self.tick_rate,
            self.server_index,
            self.client_send_index,
            self.server_send_index,
        );
        let div = |interval: Option<u32>, default: u32| {
            interval
                .filter(|&d| d > 0)
                .map_or(default, |d| (self.tick_rate / d).max(1))
        };
        [
            fallback[0],
            div(self.client_send_interval, fallback[1]),
            div(self.server_tick_interval, fallback[2]),
            div(self.server_send_interval, fallback[3]),
        ]
    }
}

/// The tick rate and player count from a serialized NetworkProjectConfig (its
/// Simulation section), or Fusion's defaults (60, 10). Fusion 1 says `TickRate` and
/// `DefaultPlayers`; Fusion 2 `TickRateSelection: {Client, ServerIndex, ...}` (and in
/// Fusion 2.1, `ServerTickInterval`, `ClientSendInterval`, `ServerSendInterval`) and
/// `PlayerCount`.
pub(super) fn config_numbers(config: Option<&str>) -> ConfigNumbers {
    let number = |within: &str, quoted_key: &str| -> Option<f64> {
        let at = within.find(quoted_key)? + quoted_key.len();
        let rest = within
            .get(at..)?
            .trim_start()
            .strip_prefix(':')?
            .trim_start();
        let end = rest
            .find(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == '-'))
            .unwrap_or(rest.len());
        rest.get(..end)?.parse().ok()
    };
    let c = config.unwrap_or("");
    let selection = c.find("\"TickRateSelection\"").and_then(|at| {
        let s = c.get(at..)?;
        s.get(..s.find('}').unwrap_or(s.len()))
    });
    let index = |key: &str| {
        selection
            .and_then(|s| number(s, key))
            .filter(|i| (0.0..8.0).contains(i))
            .map_or(0, |i| i as u32)
    };
    let interval = |key: &str| {
        selection
            .and_then(|s| number(s, key))
            .filter(|i| (1.0..=256.0).contains(i))
            .map(|i| i as u32)
    };
    let tick_rate = selection
        .and_then(|s| number(s, "\"Client\""))
        .or_else(|| number(c, "\"TickRate\""))
        .filter(|t| *t >= 1.0)
        .map_or(60, |t| (t as u32).min(1000));
    let players = number(c, "\"PlayerCount\"")
        .or_else(|| number(c, "\"DefaultPlayers\""))
        .filter(|p| *p >= 1.0)
        .map_or(10, |p| p as usize);
    ConfigNumbers {
        tick_rate,
        players,
        server_index: index("\"ServerIndex\""),
        client_send_index: index("\"ClientSendIndex\""),
        server_send_index: index("\"ServerSendIndex\""),
        server_tick_interval: interval("\"ServerTickInterval\""),
        client_send_interval: interval("\"ClientSendInterval\""),
        server_send_interval: interval("\"ServerSendInterval\""),
    }
}
