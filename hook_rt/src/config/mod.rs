//! The hook's settings: the launcher's `PEERPARTY_*` variables (protocol/src/env.rs),
//! read in one place, and what can change while the game runs.
//!
//! `HookConfig::global()` is the process's settings, read once at the first ask: the
//! launcher sets them before the game starts and nothing changes them after (the
//! settings the overlay changes live are settings.rs's). Values are read forgivingly, as
//! protocol/src/env.rs says: a switch is any of its yes or no words, any case, spaces
//! around ignored.
//!
//! Tests build a `HookConfig` directly with `from_lookup` or `from_vars` without mutating
//! the process environment.
//!
//! - settings.rs: settings the overlay can change live.
//! - modes.rs: per service, LAN stand-in or the official servers.
//! - hooks.rs: the player's hooks files, for functions found by their bytes.

pub mod hooks;
pub mod settings;

use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, Ordering};

use peerparty_protocol::env::{self, SdkMode};

/// Every `PEERPARTY_*` variable the hook reads. A switch that can be on, off or left to
/// PeerParty (`Option<bool>`) is None when it's unset or says neither.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "orthogonal PEERPARTY_* environment config flags"
)]
pub struct HookConfig {
    /// `PEERPARTY_ACTIVE`: the game was started through PeerParty (set at all).
    pub active: bool,
    /// `PEERPARTY_VERSION`: the launcher's version.
    pub version: Option<String>,
    /// `PEERPARTY_GAME`: the game's key on the LAN, in place of the exe's name.
    pub game: Option<String>,
    /// `PEERPARTY_DEDICATED`: the dedicated server this copy is (or `0`).
    pub dedicated: Option<String>,
    /// `PEERPARTY_COMPANION_OF`: the parent game's PeerId (hex), for a companion server child.
    pub companion_of: Option<String>,
    /// `PEERPARTY_EXE`: the launcher's exe, to inject a child of the other bitness.
    pub exe: Option<String>,
    /// `PEERPARTY_GAME_ROOT`: the folder the game's own processes are started from.
    pub game_root: Option<String>,
    /// `PEERPARTY_FOLLOW`: follow the processes a launcher starts into the game.
    pub follow: bool,
    /// `PEERPARTY_LOG_DIR`: where the log goes.
    pub log_dir: Option<PathBuf>,
    /// `PEERPARTY_IPC` (else `PEERPARTY_PIPE`): the launcher's pipe or socket.
    pub ipc: Option<String>,
    /// `PEERPARTY_NETWORK=official`: Official Servers. Every networking layer counts as
    /// skipped (`catalog::is_network_layer`), every service's mode as official, and there
    /// is no LAN engine, internet play or voice: only PeerParty's local features run.
    pub official_network: bool,
    /// `PEERPARTY_SKIP`: layers turned off for this game, lowercase.
    pub skip: Vec<String>,
    /// `PEERPARTY_SCREEN_OFF`: split screen's ways of fitting the game to its pane turned
    /// off (`catalog::SCREEN_METHODS`, or `all`), lowercase.
    pub screen_off: Vec<String>,
    /// `PEERPARTY_MODE_<SDK>`: each service's mode as written, by lowercase id.
    pub modes: Vec<(String, String)>,
    /// `PEERPARTY_ROOM` (non-empty) and `PEERPARTY_PUBLIC`: internet play.
    pub room: Option<String>,
    pub public: Option<bool>,

    /// `PEERPARTY_MULTI_INSTANCE`: a second copy may start (set at all).
    pub multi_instance: bool,
    /// `PEERPARTY_VRAM_SHARE`: split-screen copy count (`2..=16`) for fair-share VRAM
    /// budget reporting (`video/vram.rs`).
    pub vram_share: Option<u32>,
    /// `PEERPARTY_CPU_CORES`: logical processor count cap (`1..=256`) for split-screen
    /// copies (`cpu.rs`).
    pub cpu_cores: Option<u32>,
    /// `PEERPARTY_COPY_SAVES` (set at all), `PEERPARTY_STEAM_SAVES`,
    /// `PEERPARTY_SEPARATE_SAVES`.
    pub copy_saves: bool,
    pub steam_saves: Option<bool>,
    pub separate_saves: Option<bool>,
    /// `PEERPARTY_SAVE_GAME`: the game's id for its players' saves.
    pub save_game: Option<String>,
    /// `PEERPARTY_PLAYER_SLOT`: the player this copy plays as (0 is player 1).
    pub player_slot: Option<u32>,
    /// `PEERPARTY_SAVE_SEED`, `PEERPARTY_SAVE_WATCH`.
    pub save_seed: bool,
    pub save_watch: bool,
    /// `PEERPARTY_SAVE_PATHS`, `PEERPARTY_SHARED_SAVE_PATHS`: full paths.
    pub save_paths: Vec<String>,
    pub shared_save_paths: Vec<String>,
    /// `PEERPARTY_SWAP=inline`: functions are swapped in place, not in import tables.
    pub swap_inline: bool,
    /// `PEERPARTY_INVITES`: its starting value.
    pub invites: String,
    /// `PEERPARTY_VOICE`, `PEERPARTY_VOICE_AEC`.
    pub voice: Option<bool>,
    pub voice_aec: Option<bool>,

    /// The services' own switches: `PEERPARTY_PHOTON`, `_PLAYFAB`, `_UGS`, `_RALLYHERE`,
    /// `_XBL`, `_DEMONWARE`, `_SHIFT`, `_VIVOX`.
    pub photon: Option<bool>,
    pub playfab: Option<bool>,
    pub ugs: Option<bool>,
    pub rallyhere: Option<bool>,
    /// `PEERPARTY_RALLYHERE_HOSTS`: the RallyHere API's hosts, as written (empty when unset).
    pub rallyhere_hosts: Vec<String>,
    pub xbl: Option<bool>,
    pub demonware: Option<bool>,
    pub shift: Option<bool>,
    pub vivox: Option<bool>,
    /// `PEERPARTY_XBL_REAL`: pass the privacy calls on to the real Xbox Live.
    pub xbl_real: Option<bool>,
    /// `PEERPARTY_STEAM_ACCOUNTS`: each PC's SteamID its own, `PEERPARTY_STEAM_DUMP`.
    pub steam_accounts: Option<bool>,
    pub steam_dump: String,
    /// `PEERPARTY_STEAM_WEB`: PeerParty answers Steam's Web API host (steam/web.rs).
    pub steam_web: Option<bool>,
    /// `PEERPARTY_PHOTON_TRACE`, `PEERPARTY_XBL_TRACE`, `PEERPARTY_SHIFT_TRACE`: log every message.
    pub photon_trace: bool,
    pub xbl_trace: bool,
    pub shift_trace: bool,
    /// `PEERPARTY_HTTP_TRACE`: log the game's HTTP calls to known services (curl/).
    pub http_trace: bool,
    /// `PEERPARTY_PATTERNS_DIR`: the pattern files' folder (hooks.rs) in place of the usual one.
    pub patterns_dir: Option<PathBuf>,
    /// `PEERPARTY_PHOTON_IP`: a loopback address for the Photon servers (tests).
    pub photon_ip: Option<std::net::Ipv4Addr>,
    /// The stand-ins' folders, for tests: `PEERPARTY_PLAYFAB_DIR`, `_UGS_DIR`,
    /// `_RALLYHERE_DIR`, `_GALAXY_DIR`, `_DEMONWARE_DIR` (non-empty).
    pub playfab_dir: Option<PathBuf>,
    pub ugs_dir: Option<PathBuf>,
    pub rallyhere_dir: Option<PathBuf>,
    pub galaxy_dir: Option<PathBuf>,
    pub demonware_dir: Option<PathBuf>,
}

impl HookConfig {
    /// The settings in this process's environment now.
    pub fn from_env() -> HookConfig {
        Self::from_vars(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        )
    }

    /// The settings in `vars` (arbitrary `(key, value)` pairs, including any
    /// `PEERPARTY_MODE_<SDK>` overrides outside the static catalog). Keys are matched
    /// ASCII case-insensitively to match Windows environment variable semantics.
    pub fn from_vars(vars: impl IntoIterator<Item = (String, String)>) -> HookConfig {
        let entries: Vec<(String, String)> = vars.into_iter().collect();
        let prefix_len = env::MODE_PREFIX.len();
        let modes = entries
            .iter()
            .filter_map(|(k, v)| {
                let prefix = k.get(..prefix_len)?;
                if !prefix.eq_ignore_ascii_case(env::MODE_PREFIX) {
                    return None;
                }
                Some((k[prefix_len..].to_ascii_lowercase(), v.clone()))
            })
            .collect();
        HookConfig {
            modes,
            ..HookConfig::from_lookup(|k| {
                entries
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(k))
                    .map(|(_, v)| v.clone())
            })
        }
    }

    /// The settings `get` gives (a variable's value, None when unset). Modes are read
    /// by name: those `get` gives for the services in the catalog.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> HookConfig {
        let text = |k: &str| get(k).filter(|v| !v.trim().is_empty());
        let switch = |k: &str| get(k).as_deref().and_then(env::parse_bool);
        let dir = |k: &str| text(k).map(PathBuf::from);
        let modes = peerparty_protocol::catalog::LAYERS
            .iter()
            .map(|l| l.id)
            .chain(["steamid"])
            .filter_map(|id| Some((id.to_string(), get(&env::mode_env_key(id))?)))
            .collect();
        let official_network = get(env::NETWORK).is_some_and(|v| env::official_network(&v));
        HookConfig {
            active: get(env::ACTIVE).is_some(),
            official_network,
            version: get(env::VERSION),
            game: get(env::GAME),
            dedicated: get(env::DEDICATED),
            companion_of: text(env::COMPANION_OF).map(|v| v.trim().to_ascii_lowercase()),
            exe: get(env::EXE),
            game_root: get(env::GAME_ROOT),
            follow: switch(env::FOLLOW) == Some(true),
            log_dir: get(env::LOG_DIR).map(PathBuf::from),
            ipc: text(env::IPC).or_else(|| text(env::PIPE)),
            skip: env::parse_list(&get(env::SKIP).unwrap_or_default())
                .into_iter()
                .map(str::to_ascii_lowercase)
                .collect(),
            screen_off: env::parse_list(&get(env::SCREEN_OFF).unwrap_or_default())
                .into_iter()
                .map(str::to_ascii_lowercase)
                .collect(),
            modes,
            // Official Servers: no internet play, whatever else asks.
            room: text(env::ROOM).filter(|_| !official_network),
            public: switch(env::PUBLIC).filter(|_| !official_network),
            multi_instance: get(env::MULTI_INSTANCE).is_some(),
            vram_share: text(env::VRAM_SHARE)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&n| (2..=16).contains(&n)),
            cpu_cores: text(env::CPU_CORES)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&n| (1..=256).contains(&n)),
            copy_saves: get(env::COPY_SAVES).is_some(),
            steam_saves: switch(env::STEAM_SAVES),
            separate_saves: switch(env::SEPARATE_SAVES),
            save_game: text(env::SAVE_GAME)
                .map(|v| v.trim().to_string())
                .filter(|v| peerparty_protocol::saves::valid_game_id(v)),
            player_slot: text(env::PLAYER_SLOT)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|s| *s < peerparty_protocol::saves::MAX_PLAYERS),
            save_seed: switch(env::SAVE_SEED) == Some(true),
            save_watch: switch(env::SAVE_WATCH) == Some(true),
            save_paths: env::path_list(&get(env::SAVE_PATHS).unwrap_or_default())
                .into_iter()
                .map(String::from)
                .collect(),
            shared_save_paths: env::path_list(&get(env::SHARED_SAVE_PATHS).unwrap_or_default())
                .into_iter()
                .map(String::from)
                .collect(),
            swap_inline: get(env::SWAP).is_some_and(|v| v.trim().eq_ignore_ascii_case("inline")),
            invites: get(env::INVITES).unwrap_or_default(),
            voice: if official_network {
                Some(false)
            } else {
                switch(env::VOICE)
            },
            voice_aec: switch(env::VOICE_AEC),
            photon: switch(env::PHOTON),
            playfab: switch(env::PLAYFAB),
            ugs: switch(env::UGS),
            rallyhere: switch(env::RALLYHERE),
            rallyhere_hosts: env::parse_list(&get(env::RALLYHERE_HOSTS).unwrap_or_default())
                .into_iter()
                .map(String::from)
                .collect(),
            xbl: switch(env::XBL),
            demonware: switch(env::DEMONWARE),
            shift: switch(env::SHIFT),
            vivox: switch(env::VIVOX),
            xbl_real: switch(env::XBL_REAL),
            steam_accounts: switch(env::STEAM_ACCOUNTS),
            steam_dump: get(env::STEAM_DUMP).unwrap_or_default(),
            steam_web: switch(env::STEAM_WEB),
            photon_trace: switch(env::PHOTON_TRACE) == Some(true),
            xbl_trace: switch(env::XBL_TRACE) == Some(true),
            shift_trace: switch(env::SHIFT_TRACE) == Some(true),
            http_trace: switch(env::HTTP_TRACE) == Some(true),
            patterns_dir: dir(env::PATTERNS_DIR),
            photon_ip: text(env::PHOTON_IP)
                .and_then(|v| v.trim().parse::<std::net::Ipv4Addr>().ok())
                .filter(|ip| ip.is_loopback()),
            playfab_dir: dir(env::PLAYFAB_DIR),
            ugs_dir: dir(env::UGS_DIR),
            rallyhere_dir: dir(env::RALLYHERE_DIR),
            galaxy_dir: dir(env::GALAXY_DIR),
            demonware_dir: dir(env::DEMONWARE_DIR),
        }
    }

    /// The process's settings (see the module comment).
    pub fn global() -> &'static HookConfig {
        let p = CURRENT.load(Ordering::Acquire);
        if !p.is_null() {
            // SAFETY: set below from a leaked Box and never freed.
            return unsafe { &*p };
        }
        let fresh = Box::into_raw(Box::new(HookConfig::from_env()));
        match CURRENT.compare_exchange(
            std::ptr::null_mut(),
            fresh,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => unsafe { &*fresh },
            Err(first) => {
                // Another thread read them first: its copy is the one.
                drop(unsafe { Box::from_raw(fresh) });
                unsafe { &*first }
            }
        }
    }

    /// Whether layer `id` is off: in `PEERPARTY_SKIP` (case aside), or a networking layer
    /// with Official Servers on.
    pub fn skips(&self, id: &str) -> bool {
        (self.official_network && peerparty_protocol::catalog::is_network_layer(id))
            || self.skip.iter().any(|s| s.eq_ignore_ascii_case(id))
    }

    /// Whether split screen's way `id` of fitting the game to its pane is on
    /// (`PEERPARTY_SCREEN_OFF` doesn't name it, or `all`).
    pub fn screen_on(&self, id: &str) -> bool {
        !self
            .screen_off
            .iter()
            .any(|s| s == "all" || s.eq_ignore_ascii_case(id))
    }

    /// Service `id`'s mode as written (`PEERPARTY_MODE_<ID>`), trimmed and lowercase;
    /// empty when unset. With Official Servers on, every service's is `official`.
    pub fn mode_text(&self, id: &str) -> String {
        if self.official_network {
            return SdkMode::Official.as_str().to_string();
        }
        self.modes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(id))
            .map(|(_, v)| v.trim().to_ascii_lowercase())
            .unwrap_or_default()
    }

    /// Service `id`'s mode (LAN when unset or unknown).
    pub fn mode(&self, id: &str) -> SdkMode {
        env::parse_mode(&self.mode_text(id))
    }

    /// Test-override directory for a stand-in store: checks the live process environment
    /// first (test harnesses like `pf_rest_test.py` / `galaxy_test.py` set `PEERPARTY_*_DIR`
    /// after `DllMain`), falling back to the value captured at startup.
    fn live_dir(key: &str, cached: Option<&PathBuf>) -> Option<PathBuf> {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| cached.cloned())
    }

    pub fn playfab_dir(&self) -> Option<PathBuf> {
        Self::live_dir(env::PLAYFAB_DIR, self.playfab_dir.as_ref())
    }

    pub fn ugs_dir(&self) -> Option<PathBuf> {
        Self::live_dir(env::UGS_DIR, self.ugs_dir.as_ref())
    }

    pub fn rallyhere_dir(&self) -> Option<PathBuf> {
        Self::live_dir(env::RALLYHERE_DIR, self.rallyhere_dir.as_ref())
    }

    pub fn galaxy_dir(&self) -> Option<PathBuf> {
        Self::live_dir(env::GALAXY_DIR, self.galaxy_dir.as_ref())
    }

    pub fn demonware_dir(&self) -> Option<PathBuf> {
        Self::live_dir(env::DEMONWARE_DIR, self.demonware_dir.as_ref())
    }
}

static CURRENT: AtomicPtr<HookConfig> = AtomicPtr::new(std::ptr::null_mut());

/// Whether split screen's way `id` of fitting the game to its pane is on for this copy
/// (`HookConfig::screen_on`); says once in the log when one is off.
pub fn screen_on(id: &str) -> bool {
    let on = HookConfig::global().screen_on(id);
    if !on {
        static TOLD: peerparty_core::sync::Mutex<Vec<String>> =
            peerparty_core::sync::Mutex::new(Vec::new());
        let first = {
            let mut t = crate::sys::lock(&TOLD);
            !t.iter().any(|x| x == id) && {
                t.push(id.to_string());
                true
            }
        };
        if first {
            crate::log!(
                "screen: split screen's \"{id}\" way of fitting the game to its pane is off (PEERPARTY_SCREEN_OFF)"
            );
        }
    }
    on
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(pairs: &[(&str, &str)]) -> HookConfig {
        HookConfig::from_lookup(|k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn nothing_set_is_every_default() {
        let c = from(&[]);
        assert_eq!(c, HookConfig::default());
        assert!(!c.skips("photon"));
        assert_eq!(c.mode("photon"), SdkMode::Lan);
    }

    #[test]
    fn screen_methods_are_turned_off_by_name_or_all() {
        let c = from(&[("PEERPARTY_SCREEN_OFF", "Guess, frame_fit")]);
        assert!(!c.screen_on("guess") && !c.screen_on("frame_fit"));
        assert!(c.screen_on("unity") && c.screen_on("swapchain_fit"));
        let all = from(&[("PEERPARTY_SCREEN_OFF", "all")]);
        assert!(
            peerparty_protocol::catalog::SCREEN_METHODS
                .iter()
                .all(|m| !all.screen_on(m))
        );
        assert!(from(&[]).screen_on("guess"));
    }

    #[test]
    fn values_are_read_forgivingly() {
        let c = from(&[
            ("PEERPARTY_ACTIVE", ""),
            ("PEERPARTY_SKIP", "Photon, UGS;eos"),
            ("PEERPARTY_PLAYFAB", " 1 "),
            ("PEERPARTY_UGS", "off"),
            ("PEERPARTY_PHOTON", "maybe"),
            ("PEERPARTY_XBL_TRACE", "YES"),
            ("PEERPARTY_HTTP_TRACE", "no"),
            ("PEERPARTY_PATTERNS_DIR", r"C:\h"),
            ("PEERPARTY_SWAP", "Inline"),
            ("PEERPARTY_ROOM", "   "),
            ("PEERPARTY_PIPE", r"\\.\pipe\x"),
            ("PEERPARTY_UGS_DIR", ""),
            ("PEERPARTY_RALLYHERE", "1"),
            (
                "PEERPARTY_RALLYHERE_HOSTS",
                "a.example.test, b.example.test;c.example.test",
            ),
            ("PEERPARTY_RALLYHERE_DIR", r"C:\rh"),
            ("PEERPARTY_GALAXY_DIR", r"C:\g"),
            ("PEERPARTY_DEMONWARE_DIR", r"C:\dw"),
            ("PEERPARTY_SHIFT", "1"),
            ("PEERPARTY_SHIFT_TRACE", "yes"),
            ("PEERPARTY_MODE_PHOTON", " Official "),
            ("PEERPARTY_MODE_STEAMID", "Shared"),
        ]);
        assert!(c.active, "set, even empty");
        assert!(c.skips("photon") && c.skips("ugs") && c.skips("EOS") && !c.skips("steam"));
        assert_eq!(
            (c.playfab, c.ugs, c.photon),
            (Some(true), Some(false), None)
        );
        assert!(c.xbl_trace && c.shift_trace && c.swap_inline && !c.http_trace);
        assert_eq!(c.shift, Some(true));
        assert_eq!(c.patterns_dir, Some(PathBuf::from(r"C:\h")));
        assert_eq!(c.room, None, "only spaces is no room");
        assert_eq!(c.ipc.as_deref(), Some(r"\\.\pipe\x"));
        assert_eq!(c.ugs_dir, None);
        assert_eq!(c.rallyhere, Some(true));
        assert_eq!(
            c.rallyhere_hosts,
            ["a.example.test", "b.example.test", "c.example.test"]
        );
        assert_eq!(c.rallyhere_dir, Some(PathBuf::from(r"C:\rh")));
        assert_eq!(c.galaxy_dir, Some(PathBuf::from(r"C:\g")));
        assert_eq!(c.demonware_dir, Some(PathBuf::from(r"C:\dw")));
        assert_eq!(c.mode("photon"), SdkMode::Official);
        assert_eq!(c.mode_text("steamid"), "shared");
    }

    #[test]
    fn official_servers_turn_every_networking_layer_off() {
        let c = from(&[
            ("PEERPARTY_ACTIVE", "1"),
            ("PEERPARTY_NETWORK", " Official "),
            ("PEERPARTY_MODE_PHOTON", "lan"),
            ("PEERPARTY_MODE_STEAMID", "auto"),
            ("PEERPARTY_ROOM", "abcd-efgh"),
            ("PEERPARTY_PUBLIC", "1"),
            ("PEERPARTY_VOICE", "1"),
        ]);
        assert!(c.official_network && c.active);
        for id in [
            "steam",
            "eos",
            "photon",
            "ugs",
            "playfab",
            "galaxy",
            "demonware",
            "shift",
            "xboxlive",
            "xgameui",
            "vivox",
            "party",
            "pfmp",
            "invite",
            "ipfwd",
            "dns",
            "swap",
            "curl",
            "steamown",
            "calls",
        ] {
            assert!(c.skips(id), "{id} is off");
        }
        // What only this PC needs stays on.
        for id in ["padblock", "present", "vlan", "input", "video"] {
            assert!(!c.skips(id), "{id} stays on");
        }
        for id in [
            "photon",
            "eos",
            "steam",
            "steamid",
            "demonware",
            "shift",
            "anything",
        ] {
            assert_eq!(c.mode(id), SdkMode::Official, "{id}");
        }
        assert_eq!((c.room, c.public, c.voice), (None, None, Some(false)));
        // PeerParty's network (the default) leaves everything as set.
        let c = from(&[
            ("PEERPARTY_NETWORK", "peerparty"),
            ("PEERPARTY_MODE_PHOTON", "lan"),
            ("PEERPARTY_SKIP", "dns"),
        ]);
        assert!(!c.official_network && !c.skips("steam") && c.skips("dns"));
        assert_eq!(c.mode("photon"), SdkMode::Lan);
    }

    #[test]
    fn the_pipe_prefers_ipc() {
        assert_eq!(
            from(&[("PEERPARTY_IPC", "tcp:1"), ("PEERPARTY_PIPE", "p")])
                .ipc
                .as_deref(),
            Some("tcp:1")
        );
    }

    #[test]
    fn from_vars_reads_arbitrary_mode_variables() {
        let with_mode = HookConfig::from_vars([(
            "PEERPARTY_MODE_CONFIGTESTSDK".to_string(),
            "auto".to_string(),
        )]);
        assert_eq!(with_mode.mode("configtestsdk"), SdkMode::Auto);
        let without_mode = HookConfig::from_vars(std::iter::empty());
        assert_eq!(without_mode.mode("configtestsdk"), SdkMode::Lan);
    }

    #[test]
    fn from_vars_matches_keys_case_insensitively() {
        let c = HookConfig::from_vars([
            ("peerparty_active".to_string(), "1".to_string()),
            ("PeerParty_Room".to_string(), "abcd-efgh".to_string()),
            ("peerparty_mode_photon".to_string(), "official".to_string()),
            ("peerparty_mode_customsdk".to_string(), "auto".to_string()),
            ("Ω_NON_ASCII_KEY".to_string(), "ignored".to_string()),
        ]);
        assert!(c.active);
        assert_eq!(c.room.as_deref(), Some("abcd-efgh"));
        assert_eq!(c.mode("photon"), SdkMode::Official);
        assert_eq!(c.mode("customsdk"), SdkMode::Auto);
    }
}
