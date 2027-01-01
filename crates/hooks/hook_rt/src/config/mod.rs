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
//! - hooks.rs: the player's hooks files, for functions found by their bytes.

pub mod hooks;
pub mod settings;

use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, Ordering};

use peerparty_protocol::env::{self, SdkMode};

/// Process identity, launcher wiring, and child-process following settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessConfig {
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
    /// `PEERPARTY_SHARE_OVERLAY`: child spawned under `Follow::Share`; run in
    /// overlay-only mode while the parent wrapper keeps networking active.
    pub share_overlay: bool,
    /// `PEERPARTY_IPC` (else `PEERPARTY_PIPE`): the launcher's pipe or socket.
    pub ipc: Option<String>,
    /// `PEERPARTY_SWAP=inline`: functions are swapped in place, not in import tables.
    pub swap_inline: bool,
    /// `PEERPARTY_INVITES`: its starting value.
    pub invites: String,
}

/// Network mode, layer skips, internet room/public play, and voice settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetworkConfig {
    /// `PEERPARTY_NETWORK=official`: Official Servers. Every networking layer counts as
    /// skipped (`catalog::is_network_layer`), every service's mode as official, and there
    /// is no LAN engine, internet play or voice: only PeerParty's local features run.
    pub official: bool,
    /// `PEERPARTY_SKIP`: layers turned off for this game, lowercase.
    pub skip: Vec<String>,
    /// `PEERPARTY_MODE_<SDK>`: each service's mode as written, by lowercase id.
    pub modes: Vec<(String, String)>,
    /// `PEERPARTY_ROOM` (non-empty): internet room code.
    pub room: Option<String>,
    /// `PEERPARTY_PUBLIC`: whether public internet play is enabled.
    pub public: Option<bool>,
    /// `PEERPARTY_VOICE`: whether voice chat is enabled.
    pub voice: Option<bool>,
    /// `PEERPARTY_VOICE_AEC`: whether acoustic echo cancellation is enabled.
    pub voice_aec: Option<bool>,
}

/// Multi-instance, split-screen slot, screen-fitting, and resource-cap settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SplitScreenConfig {
    /// `PEERPARTY_MULTI_INSTANCE`: a second copy may start (set at all).
    pub multi_instance: bool,
    /// `PEERPARTY_PLAYER_SLOT`: the player this copy plays as (0 is player 1).
    pub player_slot: Option<u32>,
    /// `PEERPARTY_SCREEN_OFF`: split screen's ways of fitting the game to its pane turned
    /// off (`catalog::SCREEN_METHODS`, or `all`), lowercase.
    pub screen_off: Vec<String>,
    /// `PEERPARTY_VRAM_SHARE`: split-screen copy count (`2..=16`) for fair-share VRAM
    /// budget reporting (`video/vram.rs`).
    pub vram_share: Option<u32>,
    /// `PEERPARTY_CPU_CORES`: logical processor count cap (`1..=256`) for split-screen
    /// copies (`cpu.rs`).
    pub cpu_cores: Option<u32>,
}

/// Save-file isolation, seeding, watching, and path override settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavesConfig {
    /// `PEERPARTY_COPY_SAVES` (set at all): copy saves into the isolated slot directory.
    pub copy_saves: bool,
    /// `PEERPARTY_STEAM_SAVES`: isolate Steam cloud/remote saves per slot.
    pub steam_saves: Option<bool>,
    /// `PEERPARTY_SEPARATE_SAVES`: redirect local save paths per slot.
    pub separate_saves: Option<bool>,
    /// `PEERPARTY_SAVE_GAME`: the game's id for its players' saves.
    pub save_game: Option<String>,
    /// `PEERPARTY_SAVE_SEED`: seed new slot saves from the main save directory.
    pub save_seed: bool,
    /// `PEERPARTY_SAVE_WATCH`: watch and report save directory accesses.
    pub save_watch: bool,
    /// `PEERPARTY_SAVE_PATHS`: explicit per-slot save path overrides.
    pub save_paths: Vec<String>,
    /// `PEERPARTY_SHARED_SAVE_PATHS`: paths kept shared across slots.
    pub shared_save_paths: Vec<String>,
}

/// Per-SDK stand-in toggles, hosts, Steam overrides, and test store directories.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SdkConfig {
    /// `PEERPARTY_PHOTON`: Photon stand-in toggle.
    pub photon: Option<bool>,
    /// `PEERPARTY_PLAYFAB`: PlayFab stand-in toggle.
    pub playfab: Option<bool>,
    /// `PEERPARTY_UGS`: Unity Gaming Services stand-in toggle.
    pub ugs: Option<bool>,
    /// `PEERPARTY_RALLYHERE`: RallyHere stand-in toggle.
    pub rallyhere: Option<bool>,
    /// `PEERPARTY_RALLYHERE_HOSTS`: the RallyHere API's hosts, as written (empty when unset).
    pub rallyhere_hosts: Vec<String>,
    /// `PEERPARTY_NAKAMA`: Nakama stand-in toggle.
    pub nakama: Option<bool>,
    /// `PEERPARTY_NAKAMA_HOSTS`: custom Nakama API/WebSocket hosts, as written (empty when unset).
    pub nakama_hosts: Vec<String>,
    /// `PEERPARTY_ACCELBYTE`: AccelByte stand-in toggle.
    pub accelbyte: Option<bool>,
    /// `PEERPARTY_ACCELBYTE_HOSTS`: custom AccelByte API/WebSocket hosts, as written (empty when unset).
    pub accelbyte_hosts: Vec<String>,
    /// `PEERPARTY_PROS`: PROS/Hydra stand-in toggle.
    pub pros: Option<bool>,
    /// `PEERPARTY_PROS_HOSTS`: custom PROS/Hydra hosts, as written (empty when unset).
    pub pros_hosts: Vec<String>,
    /// `PEERPARTY_COHERENCE`: coherence stand-in toggle.
    pub coherence: Option<bool>,
    /// `PEERPARTY_COHERENCE_HOSTS`: custom coherence Cloud/API hosts, as written (empty when unset).
    pub coherence_hosts: Vec<String>,
    /// `PEERPARTY_LOOTLOCKER`: LootLocker stand-in toggle.
    pub lootlocker: Option<bool>,
    /// `PEERPARTY_LOOTLOCKER_HOSTS`: custom LootLocker Game API hosts, as written (empty when unset).
    pub lootlocker_hosts: Vec<String>,
    /// `PEERPARTY_BEAMABLE`: Beamable stand-in toggle.
    pub beamable: Option<bool>,
    /// `PEERPARTY_BEAMABLE_HOSTS`: custom Beamable API hosts, as written (empty when unset).
    pub beamable_hosts: Vec<String>,
    /// `PEERPARTY_NORMCORE`: Normcore stand-in toggle.
    pub normcore: Option<bool>,
    /// `PEERPARTY_NORMCORE_HOSTS`: custom Normcore matcher hosts, as written (empty when unset).
    pub normcore_hosts: Vec<String>,
    /// `PEERPARTY_COLYSEUS`: Colyseus stand-in toggle.
    pub colyseus: Option<bool>,
    /// `PEERPARTY_COLYSEUS_HOSTS`: custom Colyseus hosts, as written (empty when unset).
    pub colyseus_hosts: Vec<String>,
    /// `PEERPARTY_PRAGMA`: Pragma stand-in toggle.
    pub pragma: Option<bool>,
    /// `PEERPARTY_PRAGMA_HOSTS`: custom Pragma hosts, as written (empty when unset).
    pub pragma_hosts: Vec<String>,
    /// `PEERPARTY_BRAINCLOUD`: brainCloud stand-in toggle.
    pub braincloud: Option<bool>,
    /// `PEERPARTY_BRAINCLOUD_HOSTS`: custom brainCloud hosts, as written (empty when unset).
    pub braincloud_hosts: Vec<String>,
    /// `PEERPARTY_HYDRA`: Hydra stand-in toggle.
    pub hydra: Option<bool>,
    /// `PEERPARTY_HYDRA_HOSTS`: custom Hydra hosts, as written (empty when unset).
    pub hydra_hosts: Vec<String>,
    /// `PEERPARTY_XBL`: Xbox Live stand-in toggle.
    pub xbl: Option<bool>,
    /// `PEERPARTY_DEMONWARE`: Demonware stand-in toggle.
    pub demonware: Option<bool>,
    /// `PEERPARTY_SHIFT`: SHiFT stand-in toggle.
    pub shift: Option<bool>,
    /// `PEERPARTY_BLAZE`: EA Blaze stand-in toggle.
    pub blaze: Option<bool>,
    /// `PEERPARTY_UBISOFT`: Ubisoft Connect stand-in toggle.
    pub ubisoft: Option<bool>,
    /// `PEERPARTY_GAMESPY`: GameSpy stand-in toggle.
    pub gamespy: Option<bool>,
    /// `PEERPARTY_VIVOX`: Vivox stand-in toggle.
    pub vivox: Option<bool>,
    /// `PEERPARTY_ODIN`: ODIN Voice stand-in toggle.
    pub odin: Option<bool>,
    /// `PEERPARTY_AGORA`: Agora RTC stand-in toggle.
    pub agora: Option<bool>,
    /// `PEERPARTY_XBL_REAL`: pass the privacy calls on to the real Xbox Live.
    pub xbl_real: Option<bool>,
    /// `PEERPARTY_STEAM_ACCOUNTS`: each PC's SteamID its own.
    pub steam_accounts: Option<bool>,
    /// `PEERPARTY_STEAM_DUMP`: optional dump setting for Steam diagnostics.
    pub steam_dump: String,
    /// `PEERPARTY_STEAM_WEB`: PeerParty answers Steam's Web API host (steam/web.rs).
    pub steam_web: Option<bool>,
    /// `PEERPARTY_PHOTON_IP`: a loopback address for the Photon servers (tests).
    pub photon_ip: Option<std::net::Ipv4Addr>,
    /// `PEERPARTY_PLAYFAB_DIR`: test store directory override.
    pub playfab_dir: Option<PathBuf>,
    /// `PEERPARTY_UGS_DIR`: test store directory override.
    pub ugs_dir: Option<PathBuf>,
    /// `PEERPARTY_RALLYHERE_DIR`: test store directory override.
    pub rallyhere_dir: Option<PathBuf>,
    /// `PEERPARTY_NAKAMA_DIR`: test store directory override.
    pub nakama_dir: Option<PathBuf>,
    /// `PEERPARTY_ACCELBYTE_DIR`: test store directory override.
    pub accelbyte_dir: Option<PathBuf>,
    /// `PEERPARTY_PROS_DIR`: test store directory override.
    pub pros_dir: Option<PathBuf>,
    /// `PEERPARTY_COHERENCE_DIR`: test store directory override.
    pub coherence_dir: Option<PathBuf>,
    /// `PEERPARTY_LOOTLOCKER_DIR`: test store directory override.
    pub lootlocker_dir: Option<PathBuf>,
    /// `PEERPARTY_BEAMABLE_DIR`: test store directory override.
    pub beamable_dir: Option<PathBuf>,
    /// `PEERPARTY_NORMCORE_DIR`: test store directory override.
    pub normcore_dir: Option<PathBuf>,
    /// `PEERPARTY_COLYSEUS_DIR`: test store directory override.
    pub colyseus_dir: Option<PathBuf>,
    /// `PEERPARTY_PRAGMA_DIR`: test store directory override.
    pub pragma_dir: Option<PathBuf>,
    /// `PEERPARTY_BRAINCLOUD_DIR`: test store directory override.
    pub braincloud_dir: Option<PathBuf>,
    /// `PEERPARTY_HYDRA_DIR`: test store directory override.
    pub hydra_dir: Option<PathBuf>,
    /// `PEERPARTY_GALAXY_DIR`: test store directory override.
    pub galaxy_dir: Option<PathBuf>,
    /// `PEERPARTY_DEMONWARE_DIR`: test store directory override.
    pub demonware_dir: Option<PathBuf>,
}

/// Logging, pattern directory, and protocol tracing settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoggingConfig {
    /// `PEERPARTY_LOG_DIR`: where the log goes.
    pub log_dir: Option<PathBuf>,
    /// `PEERPARTY_PATTERNS_DIR`: the pattern files' folder (hooks.rs) in place of the usual one.
    pub patterns_dir: Option<PathBuf>,
    /// `PEERPARTY_PHOTON_TRACE`: log every Photon message.
    pub photon_trace: bool,
    /// `PEERPARTY_XBL_TRACE`: log every Xbox Live message.
    pub xbl_trace: bool,
    /// `PEERPARTY_SHIFT_TRACE`: log every SHiFT message.
    pub shift_trace: bool,
    /// `PEERPARTY_BLAZE_TRACE`: log every Blaze message.
    pub blaze_trace: bool,
    /// `PEERPARTY_UBISOFT_TRACE`: log every Ubisoft message.
    pub ubisoft_trace: bool,
    /// `PEERPARTY_GAMESPY_TRACE`: log every GameSpy message.
    pub gamespy_trace: bool,
    /// `PEERPARTY_HTTP_TRACE`: log the game's HTTP calls to known services (curl/).
    pub http_trace: bool,
}

/// Every `PEERPARTY_*` variable the hook reads, grouped into cohesive sub-configs.
/// A switch that can be on, off or left to PeerParty (`Option<bool>`) is None when it's
/// unset or says neither.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HookConfig {
    /// Process identity, launcher wiring, and child-following settings.
    pub process: ProcessConfig,
    /// Network mode, layer skips, internet room/public play, and voice settings.
    pub net: NetworkConfig,
    /// Multi-instance, split-screen slot, and resource-cap settings.
    pub split: SplitScreenConfig,
    /// Save-file isolation, seeding, watching, and path override settings.
    pub saves: SavesConfig,
    /// Per-SDK stand-in toggles, hosts, and test store directory overrides.
    pub sdk: SdkConfig,
    /// Logging, pattern directory, and protocol tracing settings.
    pub log: LoggingConfig,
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
        let entries: Vec<(String, String)> = vars
            .into_iter()
            .filter(|(k, _)| {
                k.get(..10)
                    .is_some_and(|p| p.eq_ignore_ascii_case("PEERPARTY_"))
            })
            .collect();
        let prefix_len = env::MODE_PREFIX.len();
        let modes = entries
            .iter()
            .filter_map(|(k, v)| {
                let prefix = k.get(..prefix_len)?;
                if !prefix.eq_ignore_ascii_case(env::MODE_PREFIX) {
                    return None;
                }
                Some((k.get(prefix_len..)?.to_ascii_lowercase(), v.clone()))
            })
            .collect();
        let mut cfg = Self::from_lookup_inner(
            |k| {
                entries
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(k))
                    .map(|(_, v)| v.clone())
            },
            false,
        );
        cfg.net.modes = modes;
        cfg
    }

    /// The settings `get` gives (a variable's value, None when unset). Modes are read
    /// by name: those `get` gives for the services in the catalog.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> HookConfig {
        Self::from_lookup_inner(get, true)
    }

    fn from_lookup_inner(get: impl Fn(&str) -> Option<String>, read_modes: bool) -> HookConfig {
        let text = |k: &str| get(k).filter(|v| !v.trim().is_empty());
        let switch = |k: &str| get(k).as_deref().and_then(env::parse_bool);
        let dir = |k: &str| text(k).map(PathBuf::from);
        let modes = if read_modes {
            peerparty_protocol::catalog::LAYERS
                .iter()
                .map(|l| l.id)
                .chain(["steamid"])
                .filter_map(|id| Some((id.to_string(), get(&env::mode_env_key(id))?)))
                .collect()
        } else {
            Vec::new()
        };
        let official_network = get(env::NETWORK).is_some_and(|v| env::official_network(&v));
        HookConfig {
            process: ProcessConfig {
                active: get(env::ACTIVE).is_some(),
                version: get(env::VERSION),
                game: get(env::GAME),
                dedicated: get(env::DEDICATED),
                companion_of: text(env::COMPANION_OF).map(|v| v.trim().to_ascii_lowercase()),
                exe: get(env::EXE),
                game_root: get(env::GAME_ROOT),
                follow: switch(env::FOLLOW) == Some(true),
                share_overlay: switch(env::SHARE_OVERLAY) == Some(true),
                ipc: text(env::IPC).or_else(|| text(env::PIPE)),
                swap_inline: get(env::SWAP)
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("inline")),
                invites: get(env::INVITES).unwrap_or_default(),
            },
            net: NetworkConfig {
                official: official_network,
                skip: env::parse_list(&get(env::SKIP).unwrap_or_default())
                    .into_iter()
                    .map(str::to_ascii_lowercase)
                    .collect(),
                modes,
                // Official Servers: no internet play, whatever else asks.
                room: text(env::ROOM).filter(|_| !official_network),
                public: switch(env::PUBLIC).filter(|_| !official_network),
                voice: if official_network {
                    Some(false)
                } else {
                    switch(env::VOICE)
                },
                voice_aec: switch(env::VOICE_AEC),
            },
            split: SplitScreenConfig {
                multi_instance: get(env::MULTI_INSTANCE).is_some(),
                player_slot: text(env::PLAYER_SLOT)
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .filter(|s| *s < peerparty_protocol::saves::MAX_PLAYERS),
                screen_off: env::parse_list(&get(env::SCREEN_OFF).unwrap_or_default())
                    .into_iter()
                    .map(str::to_ascii_lowercase)
                    .collect(),
                vram_share: text(env::VRAM_SHARE)
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .filter(|&n| (2..=16).contains(&n)),
                cpu_cores: text(env::CPU_CORES)
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .filter(|&n| (1..=256).contains(&n)),
            },
            saves: SavesConfig {
                copy_saves: get(env::COPY_SAVES).is_some(),
                steam_saves: switch(env::STEAM_SAVES),
                separate_saves: switch(env::SEPARATE_SAVES),
                save_game: text(env::SAVE_GAME)
                    .map(|v| v.trim().to_string())
                    .filter(|v| peerparty_protocol::saves::valid_game_id(v)),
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
            },
            sdk: SdkConfig {
                photon: switch(env::PHOTON),
                playfab: switch(env::PLAYFAB),
                ugs: switch(env::UGS),
                rallyhere: switch(env::RALLYHERE),
                rallyhere_hosts: env::parse_list(&get(env::RALLYHERE_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                nakama: switch(env::NAKAMA),
                nakama_hosts: env::parse_list(&get(env::NAKAMA_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                accelbyte: switch(env::ACCELBYTE),
                accelbyte_hosts: env::parse_list(&get(env::ACCELBYTE_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                pros: switch(env::PROS),
                pros_hosts: env::parse_list(&get(env::PROS_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                coherence: switch(env::COHERENCE),
                coherence_hosts: env::parse_list(&get(env::COHERENCE_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                lootlocker: switch(env::LOOTLOCKER),
                lootlocker_hosts: env::parse_list(&get(env::LOOTLOCKER_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                beamable: switch(env::BEAMABLE),
                beamable_hosts: env::parse_list(&get(env::BEAMABLE_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                normcore: switch(env::NORMCORE),
                normcore_hosts: env::parse_list(&get(env::NORMCORE_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                colyseus: switch(env::COLYSEUS),
                colyseus_hosts: env::parse_list(&get(env::COLYSEUS_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                pragma: switch(env::PRAGMA),
                pragma_hosts: env::parse_list(&get(env::PRAGMA_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                braincloud: switch(env::BRAINCLOUD),
                braincloud_hosts: env::parse_list(&get(env::BRAINCLOUD_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                hydra: switch(env::HYDRA),
                hydra_hosts: env::parse_list(&get(env::HYDRA_HOSTS).unwrap_or_default())
                    .into_iter()
                    .map(String::from)
                    .collect(),
                xbl: switch(env::XBL),
                demonware: switch(env::DEMONWARE),
                shift: switch(env::SHIFT),
                blaze: switch(env::BLAZE),
                ubisoft: switch(env::UBISOFT),
                gamespy: switch(env::GAMESPY),
                vivox: switch(env::VIVOX),
                odin: switch(env::ODIN),
                agora: switch(env::AGORA),
                xbl_real: switch(env::XBL_REAL),
                steam_accounts: switch(env::STEAM_ACCOUNTS),
                steam_dump: get(env::STEAM_DUMP).unwrap_or_default(),
                steam_web: switch(env::STEAM_WEB),
                photon_ip: text(env::PHOTON_IP)
                    .and_then(|v| v.trim().parse::<std::net::Ipv4Addr>().ok())
                    .filter(|ip| ip.is_loopback()),
                playfab_dir: dir(env::PLAYFAB_DIR),
                ugs_dir: dir(env::UGS_DIR),
                rallyhere_dir: dir(env::RALLYHERE_DIR),
                nakama_dir: dir(env::NAKAMA_DIR),
                accelbyte_dir: dir(env::ACCELBYTE_DIR),
                pros_dir: dir(env::PROS_DIR),
                coherence_dir: dir(env::COHERENCE_DIR),
                lootlocker_dir: dir(env::LOOTLOCKER_DIR),
                beamable_dir: dir(env::BEAMABLE_DIR),
                normcore_dir: dir(env::NORMCORE_DIR),
                colyseus_dir: dir(env::COLYSEUS_DIR),
                pragma_dir: dir(env::PRAGMA_DIR),
                braincloud_dir: dir(env::BRAINCLOUD_DIR),
                hydra_dir: dir(env::HYDRA_DIR),
                galaxy_dir: dir(env::GALAXY_DIR),
                demonware_dir: dir(env::DEMONWARE_DIR),
            },
            log: LoggingConfig {
                log_dir: get(env::LOG_DIR).map(PathBuf::from),
                patterns_dir: dir(env::PATTERNS_DIR),
                photon_trace: switch(env::PHOTON_TRACE) == Some(true),
                xbl_trace: switch(env::XBL_TRACE) == Some(true),
                shift_trace: switch(env::SHIFT_TRACE) == Some(true),
                blaze_trace: switch(env::BLAZE_TRACE) == Some(true),
                ubisoft_trace: switch(env::UBISOFT_TRACE) == Some(true),
                gamespy_trace: switch(env::GAMESPY_TRACE) == Some(true),
                http_trace: switch(env::HTTP_TRACE) == Some(true),
            },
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
            // SAFETY: CAS succeeded, so `fresh` is now published in `CURRENT` and never freed.
            Ok(_) => unsafe { &*fresh },
            Err(first) => {
                // Another thread read them first: its copy is the one.
                // SAFETY: CAS failed, so `fresh` is still uniquely owned by this thread.
                let leaked = unsafe { Box::from_raw(fresh) };
                drop(leaked);
                // SAFETY: `first` was published by a winning thread and is never freed.
                unsafe { &*first }
            }
        }
    }

    /// Whether layer `id` is off: in `PEERPARTY_SKIP` (case aside), or a networking layer
    /// with Official Servers on.
    pub fn skips(&self, id: &str) -> bool {
        (self.net.official && peerparty_protocol::catalog::is_network_layer(id))
            || self.net.skip.iter().any(|s| s.eq_ignore_ascii_case(id))
    }

    /// Whether split screen's way `id` of fitting the game to its pane is on
    /// (`PEERPARTY_SCREEN_OFF` doesn't name it, or `all`).
    pub fn screen_on(&self, id: &str) -> bool {
        !self
            .split
            .screen_off
            .iter()
            .any(|s| s == "all" || s.eq_ignore_ascii_case(id))
    }

    /// Service `id`'s raw trimmed mode string (`PEERPARTY_MODE_<ID>`), or `""` when unset.
    /// With Official Servers on, every service's is `official`.
    pub fn mode_str(&self, id: &str) -> &str {
        if self.net.official {
            return SdkMode::Official.as_str();
        }
        self.net
            .modes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(id))
            .map(|(_, v)| v.trim())
            .unwrap_or("")
    }

    /// Service `id`'s mode as written (`PEERPARTY_MODE_<ID>`), trimmed and lowercase;
    /// empty when unset. With Official Servers on, every service's is `official`.
    pub fn mode_text(&self, id: &str) -> String {
        self.mode_str(id).to_ascii_lowercase()
    }

    /// Service `id`'s mode (LAN when unset or unknown).
    pub fn mode(&self, id: &str) -> SdkMode {
        env::parse_mode(self.mode_str(id))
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

    peerparty_dir_getters!(
        /// Returns the PlayFab test store directory override (`PEERPARTY_PLAYFAB_DIR`).
        playfab_dir => PLAYFAB_DIR,
        /// Returns the UGS test store directory override (`PEERPARTY_UGS_DIR`).
        ugs_dir => UGS_DIR,
        /// Returns the RallyHere test store directory override (`PEERPARTY_RALLYHERE_DIR`).
        rallyhere_dir => RALLYHERE_DIR,
        /// Returns the Nakama test store directory override (`PEERPARTY_NAKAMA_DIR`).
        nakama_dir => NAKAMA_DIR,
        /// Returns the AccelByte test store directory override (`PEERPARTY_ACCELBYTE_DIR`).
        accelbyte_dir => ACCELBYTE_DIR,
        /// Returns the PROS test store directory override (`PEERPARTY_PROS_DIR`).
        pros_dir => PROS_DIR,
        /// Returns the coherence test store directory override (`PEERPARTY_COHERENCE_DIR`).
        coherence_dir => COHERENCE_DIR,
        /// Returns the LootLocker test store directory override (`PEERPARTY_LOOTLOCKER_DIR`).
        lootlocker_dir => LOOTLOCKER_DIR,
        /// Returns the Beamable test store directory override (`PEERPARTY_BEAMABLE_DIR`).
        beamable_dir => BEAMABLE_DIR,
        /// Returns the Normcore test store directory override (`PEERPARTY_NORMCORE_DIR`).
        normcore_dir => NORMCORE_DIR,
        /// Returns the Colyseus test store directory override (`PEERPARTY_COLYSEUS_DIR`).
        colyseus_dir => COLYSEUS_DIR,
        /// Returns the Pragma test store directory override (`PEERPARTY_PRAGMA_DIR`).
        pragma_dir => PRAGMA_DIR,
        /// Returns the brainCloud test store directory override (`PEERPARTY_BRAINCLOUD_DIR`).
        braincloud_dir => BRAINCLOUD_DIR,
        /// Returns the Hydra test store directory override (`PEERPARTY_HYDRA_DIR`).
        hydra_dir => HYDRA_DIR,
        /// Returns the Galaxy test store directory override (`PEERPARTY_GALAXY_DIR`).
        galaxy_dir => GALAXY_DIR,
        /// Returns the Demonware test store directory override (`PEERPARTY_DEMONWARE_DIR`).
        demonware_dir => DEMONWARE_DIR,
    );
}

macro_rules! peerparty_dir_getters {
    ($( $(#[$doc:meta])* $name:ident => $env_key:ident ),* $(,)?) => {
        $(
            $(#[$doc])*
            pub fn $name(&self) -> Option<PathBuf> {
                Self::live_dir(env::$env_key, self.sdk.$name.as_ref())
            }
        )*
    };
}
use peerparty_dir_getters;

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
            ("PEERPARTY_NAKAMA", "1"),
            ("PEERPARTY_NAKAMA_HOSTS", "nk.example.test, *.nk.test"),
            ("PEERPARTY_NAKAMA_DIR", r"C:\nk"),
            ("PEERPARTY_ACCELBYTE", "1"),
            ("PEERPARTY_ACCELBYTE_HOSTS", "ags.example.test, *.ags.test"),
            ("PEERPARTY_ACCELBYTE_DIR", r"C:\ags"),
            ("PEERPARTY_PROS", "1"),
            ("PEERPARTY_PROS_HOSTS", "pros.example.test, *.pros.test"),
            ("PEERPARTY_PROS_DIR", r"C:\pros"),
            ("PEERPARTY_COHERENCE", "1"),
            (
                "PEERPARTY_COHERENCE_HOSTS",
                "coherence.example.test, *.coherence.test",
            ),
            ("PEERPARTY_COHERENCE_DIR", r"C:\coherence"),
            ("PEERPARTY_LOOTLOCKER", "1"),
            ("PEERPARTY_LOOTLOCKER_HOSTS", "ll.example.test, *.ll.test"),
            ("PEERPARTY_LOOTLOCKER_DIR", r"C:\lootlocker"),
            ("PEERPARTY_BEAMABLE", "1"),
            (
                "PEERPARTY_BEAMABLE_HOSTS",
                "beamable.example.test, *.beamable.test",
            ),
            ("PEERPARTY_BEAMABLE_DIR", r"C:\beamable"),
            ("PEERPARTY_NORMCORE", "1"),
            (
                "PEERPARTY_NORMCORE_HOSTS",
                "normcore.example.test, *.normcore.test",
            ),
            ("PEERPARTY_NORMCORE_DIR", r"C:\normcore"),
            ("PEERPARTY_COLYSEUS", "1"),
            (
                "PEERPARTY_COLYSEUS_HOSTS",
                "colyseus.example.test, *.colyseus.test",
            ),
            ("PEERPARTY_COLYSEUS_DIR", r"C:\colyseus"),
            ("PEERPARTY_PRAGMA", "1"),
            (
                "PEERPARTY_PRAGMA_HOSTS",
                "pragma.example.test, *.pragma.test",
            ),
            ("PEERPARTY_PRAGMA_DIR", r"C:\pragma"),
            ("PEERPARTY_BRAINCLOUD", "1"),
            ("PEERPARTY_BRAINCLOUD_HOSTS", "bc.example.test, *.bc.test"),
            ("PEERPARTY_BRAINCLOUD_DIR", r"C:\braincloud"),
            ("PEERPARTY_GALAXY_DIR", r"C:\g"),
            ("PEERPARTY_DEMONWARE_DIR", r"C:\dw"),
            ("PEERPARTY_SHIFT", "1"),
            ("PEERPARTY_SHIFT_TRACE", "yes"),
            ("PEERPARTY_MODE_PHOTON", " Official "),
            ("PEERPARTY_MODE_STEAMID", "Shared"),
        ]);
        assert!(c.process.active, "set, even empty");
        assert!(c.skips("photon") && c.skips("ugs") && c.skips("EOS") && !c.skips("steam"));
        assert_eq!(
            (c.sdk.playfab, c.sdk.ugs, c.sdk.photon),
            (Some(true), Some(false), None)
        );
        assert!(c.log.xbl_trace && c.log.shift_trace && c.process.swap_inline && !c.log.http_trace);
        assert_eq!(c.sdk.shift, Some(true));
        assert_eq!(c.log.patterns_dir, Some(PathBuf::from(r"C:\h")));
        assert_eq!(c.net.room, None, "only spaces is no room");
        assert_eq!(c.process.ipc.as_deref(), Some(r"\\.\pipe\x"));
        assert_eq!(c.sdk.ugs_dir, None);
        assert_eq!(c.sdk.rallyhere, Some(true));
        assert_eq!(
            c.sdk.rallyhere_hosts,
            ["a.example.test", "b.example.test", "c.example.test"]
        );
        assert_eq!(c.sdk.rallyhere_dir, Some(PathBuf::from(r"C:\rh")));
        assert_eq!(c.sdk.nakama, Some(true));
        assert_eq!(c.sdk.nakama_hosts, ["nk.example.test", "*.nk.test"]);
        assert_eq!(c.sdk.nakama_dir, Some(PathBuf::from(r"C:\nk")));
        assert_eq!(c.sdk.accelbyte, Some(true));
        assert_eq!(c.sdk.accelbyte_hosts, ["ags.example.test", "*.ags.test"]);
        assert_eq!(c.sdk.accelbyte_dir, Some(PathBuf::from(r"C:\ags")));
        assert_eq!(c.sdk.pros, Some(true));
        assert_eq!(c.sdk.pros_hosts, ["pros.example.test", "*.pros.test"]);
        assert_eq!(c.sdk.pros_dir, Some(PathBuf::from(r"C:\pros")));
        assert_eq!(c.sdk.coherence, Some(true));
        assert_eq!(
            c.sdk.coherence_hosts,
            ["coherence.example.test", "*.coherence.test"]
        );
        assert_eq!(c.sdk.coherence_dir, Some(PathBuf::from(r"C:\coherence")));
        assert_eq!(c.sdk.lootlocker, Some(true));
        assert_eq!(c.sdk.lootlocker_hosts, ["ll.example.test", "*.ll.test"]);
        assert_eq!(c.sdk.lootlocker_dir, Some(PathBuf::from(r"C:\lootlocker")));
        assert_eq!(c.sdk.beamable, Some(true));
        assert_eq!(
            c.sdk.beamable_hosts,
            ["beamable.example.test", "*.beamable.test"]
        );
        assert_eq!(c.sdk.beamable_dir, Some(PathBuf::from(r"C:\beamable")));
        assert_eq!(c.sdk.normcore, Some(true));
        assert_eq!(
            c.sdk.normcore_hosts,
            ["normcore.example.test", "*.normcore.test"]
        );
        assert_eq!(c.sdk.normcore_dir, Some(PathBuf::from(r"C:\normcore")));
        assert_eq!(c.sdk.colyseus, Some(true));
        assert_eq!(
            c.sdk.colyseus_hosts,
            ["colyseus.example.test", "*.colyseus.test"]
        );
        assert_eq!(c.sdk.colyseus_dir, Some(PathBuf::from(r"C:\colyseus")));
        assert_eq!(c.sdk.pragma, Some(true));
        assert_eq!(c.sdk.pragma_hosts, ["pragma.example.test", "*.pragma.test"]);
        assert_eq!(c.sdk.pragma_dir, Some(PathBuf::from(r"C:\pragma")));
        assert_eq!(c.sdk.braincloud, Some(true));
        assert_eq!(c.sdk.braincloud_hosts, ["bc.example.test", "*.bc.test"]);
        assert_eq!(c.sdk.braincloud_dir, Some(PathBuf::from(r"C:\braincloud")));
        assert_eq!(c.sdk.galaxy_dir, Some(PathBuf::from(r"C:\g")));
        assert_eq!(c.sdk.demonware_dir, Some(PathBuf::from(r"C:\dw")));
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
        assert!(c.net.official && c.process.active);
        for id in [
            "steam",
            "eos",
            "photon",
            "ugs",
            "playfab",
            "galaxy",
            "discord",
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
        assert_eq!(
            (c.net.room, c.net.public, c.net.voice),
            (None, None, Some(false))
        );
        // PeerParty's network (the default) leaves everything as set.
        let c = from(&[
            ("PEERPARTY_NETWORK", "peerparty"),
            ("PEERPARTY_MODE_PHOTON", "lan"),
            ("PEERPARTY_SKIP", "dns"),
        ]);
        assert!(!c.net.official && !c.skips("steam") && c.skips("dns"));
        assert_eq!(c.mode("photon"), SdkMode::Lan);
    }

    #[test]
    fn the_pipe_prefers_ipc() {
        assert_eq!(
            from(&[("PEERPARTY_IPC", "tcp:1"), ("PEERPARTY_PIPE", "p")])
                .process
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
        assert!(c.process.active);
        assert_eq!(c.net.room.as_deref(), Some("abcd-efgh"));
        assert_eq!(c.mode("photon"), SdkMode::Official);
        assert_eq!(c.mode("customsdk"), SdkMode::Auto);
    }

    #[test]
    fn share_overlay_parses_as_bool_switch() {
        assert!(
            from(&[("PEERPARTY_SHARE_OVERLAY", "1")])
                .process
                .share_overlay
        );
        assert!(
            from(&[("PEERPARTY_SHARE_OVERLAY", " true ")])
                .process
                .share_overlay
        );
        assert!(
            !from(&[("PEERPARTY_SHARE_OVERLAY", "0")])
                .process
                .share_overlay
        );
        assert!(
            !from(&[("PEERPARTY_SHARE_OVERLAY", "off")])
                .process
                .share_overlay
        );
        assert!(!from(&[]).process.share_overlay);
    }
}
