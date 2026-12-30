//! Shared constants, state, persistence, and JSON envelope helpers for the PlayFab web API.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Instant, SystemTime};

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::log;
use crate::net;
use crate::util::json::Json;

pub(super) const NS: &str = "playfab.ticket";
pub(super) const ENTITY_TYPE: &str = "title_player_account";

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn encode_hex_8(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(16);
    for &b in bytes {
        if let Some(&hi) = HEX_UPPER.get((b >> 4) as usize) {
            out.push(hi as char);
        }
        if let Some(&lo) = HEX_UPPER.get((b & 0x0f) as usize) {
            out.push(lo as char);
        }
    }
    out
}

const MAX_SAVED_BYTES: u64 = 4 * 1024 * 1024;

/// Decodes a 16-character ASCII hex PlayFab entity id onto the stack.
pub(crate) fn decode_entity_id(s: &str) -> Option<[u8; 8]> {
    if s.len() != 16 {
        return None;
    }
    crate::util::encoding::unhex(s)?.try_into().ok()
}

/// A peer's PlayFab entity id: 16 hex digits, like PlayFab's own.
pub fn entity_of(peer: PeerId) -> String {
    encode_hex_8(&peer.0[..8])
}

/// Our entity id, or empty before the LAN is up.
pub fn entity_id() -> String {
    net::lan().map(|l| entity_of(l.me())).unwrap_or_default()
}

pub(super) fn playfab_id() -> String {
    net::lan().map(|l| playfab_of(l.me())).unwrap_or_default()
}

/// A peer's PlayFab (master player) id.
pub(super) fn playfab_of(peer: PeerId) -> String {
    encode_hex_8(&peer.0[8..])
}

pub(super) fn display_name() -> String {
    net::lan().map(|l| l.name().to_string()).unwrap_or_default()
}

pub(super) struct Ticket {
    pub(super) queue: String,
    /// Who the ticket is for: us, under whichever entity id the game signed in with.
    pub(super) entity: String,
    pub(super) data: String,
    pub(super) created: SystemTime,
    pub(super) started: Instant,
    pub(super) give_up: f64,
    pub(super) canceled: Option<&'static str>,
    pub(super) matched: Option<(String, Instant)>,
    pub(super) cleaned: bool,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) tickets: HashMap<String, Ticket>,
    pub(super) matches: HashMap<String, Vec<(String, String)>>,
    pub(super) match_order: VecDeque<String>,
    pub(super) avatar_url: String,
    pub(super) saved: Saved,
}

/// The player's statistics and user data, kept on disk.
#[derive(Default)]
pub(super) struct Saved {
    pub(super) loaded: bool,
    pub(super) stats: BTreeMap<String, f64>,
    pub(super) user: BTreeMap<String, String>,
    pub(super) publisher: BTreeMap<String, String>,
    pub(super) version: f64,
}

/// `PEERPARTY_PLAYFAB_DIR` replaces the folder, for tests.
pub(super) fn saved_path() -> Option<PathBuf> {
    use crate::util::local_store;
    let id = entity_id();
    if id.is_empty() {
        return None;
    }
    let dir = crate::config::HookConfig::global()
        .playfab_dir()
        .or_else(|| local_store::game_dir("playfab"))?;
    Some(dir.join(format!("{id}.json")))
}

pub(super) fn strings_of(j: &Json) -> BTreeMap<String, String> {
    match j {
        Json::Obj(pairs) => pairs
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect(),
        _ => BTreeMap::new(),
    }
}

pub(super) fn with_saved<T>(f: impl FnOnce(&mut Saved) -> T) -> T {
    let needs_load = !crate::playfab::lock_sdk(&STATE, "playfab.api.state")
        .saved
        .loaded;
    let loaded_data = if needs_load {
        saved_path().map(|path| {
            let text = crate::util::local_store::read_bounded(&path, MAX_SAVED_BYTES).ok();
            let parsed = text
                .as_ref()
                .and_then(|t| Json::parse(std::str::from_utf8(t).ok()?));
            if text.is_some() && parsed.is_none() {
                crate::saves::set_aside_unreadable(&path, "playfab");
            }
            parsed
        })
    } else {
        None
    };
    let mut st = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
    let s = &mut st.saved;
    if !s.loaded {
        s.loaded = true;
        if let Some(Some(j)) = loaded_data {
            if let Json::Obj(pairs) = j.get("Statistics") {
                s.stats = pairs
                    .iter()
                    .filter_map(|(k, v)| {
                        v.as_f64().filter(|n| n.is_finite()).map(|n| (k.clone(), n))
                    })
                    .collect();
            }
            s.user = strings_of(j.get("UserData"));
            s.publisher = strings_of(j.get("UserPublisherData"));
            s.version = j
                .get("DataVersion")
                .as_f64()
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
        }
    }
    f(s)
}

pub(super) fn serialize_saved(s: &Saved) -> Option<(PathBuf, String)> {
    let p = saved_path()?;
    let map = |m: &BTreeMap<String, String>| {
        Json::Obj(
            m.iter()
                .map(|(k, v)| (k.clone(), Json::str(v.clone())))
                .collect(),
        )
    };
    let j = Json::obj(vec![
        (
            "Statistics",
            Json::Obj(
                s.stats
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::Num(*v)))
                    .collect(),
            ),
        ),
        ("UserData", map(&s.user)),
        ("UserPublisherData", map(&s.publisher)),
        ("DataVersion", Json::Num(s.version)),
    ]);
    Some((p, j.to_string()))
}

/// Writes `doc` to disk. Callers must hold [`PERSIST`] across state mutation,
/// serialization, persistence, and any rollback so a concurrent writer cannot
/// commit a failed write or race the rollback.
pub(super) fn persist_saved(doc: Option<(PathBuf, String)>) -> std::io::Result<()> {
    let Some((p, body)) = doc else {
        return Ok(());
    };
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    crate::ipc::local_store("PlayFab", &p);
    if let Err(e) = crate::saves::write_whole(&p, body.as_bytes()) {
        log!(
            "playfab: couldn't save the player's data to {}: {e}",
            p.display()
        );
        return Err(e);
    }
    Ok(())
}

/// Serializes saved-state mutations with disk persistence (acquired before `STATE`).
pub(super) static PERSIST: Mutex<()> = Mutex::new("playfab.api.persist", ());
pub(super) static STATE: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new("playfab.api.state", Default::default()));
/// Matchmaking decides one ticket at a time (the LAN search before it runs without it:
/// each search takes only its own answer from the shared event queue).
pub(super) static MATCHING: Mutex<()> = Mutex::new("playfab.api.matching", ());

pub(super) fn ok(data: Json) -> (u16, String) {
    let body = Json::obj(vec![
        ("code", Json::Num(200.0)),
        ("status", Json::str("OK")),
        ("data", data),
    ]);
    (200, body.to_string())
}

pub(super) fn error(code: u16, name: &str, number: u32, message: &str) -> (u16, String) {
    let status = match code {
        404 => "NotFound",
        503 => "ServiceUnavailable",
        _ => "BadRequest",
    };
    let body = Json::obj(vec![
        ("code", Json::Num(code as f64)),
        ("status", Json::str(status)),
        ("error", Json::str(name)),
        ("errorCode", Json::Num(number as f64)),
        ("errorMessage", Json::str(message)),
    ]);
    (code, body.to_string())
}

pub(super) fn entity_key(id: &str) -> Json {
    Json::obj(vec![
        ("Id", Json::str(id)),
        ("Type", Json::str(ENTITY_TYPE)),
        ("TypeString", Json::str(ENTITY_TYPE)),
    ])
}

pub(super) fn entity_token() -> Json {
    Json::obj(vec![
        (
            "EntityToken",
            Json::str(format!("peerparty-{}", entity_id())),
        ),
        ("TokenExpiration", Json::str("2099-12-31T00:00:00.000Z")),
        ("Entity", entity_key(&entity_id())),
    ])
}

pub(super) fn data_json(m: &BTreeMap<String, String>, now: &str) -> Json {
    Json::Obj(
        m.iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    Json::obj(vec![
                        ("Value", Json::str(v.clone())),
                        ("LastUpdated", Json::str(now)),
                        ("Permission", Json::str("Private")),
                    ]),
                )
            })
            .collect(),
    )
}
