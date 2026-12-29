//! Official mode's harvest. When the RallyHere layer runs in `official` mode (the game talks
//! to the real service), the title data the service answers is kept, so that a later LAN or
//! offline run has it. curl/mod.rs sees the game's calls to the title's hosts: `watches`
//! says which ones to keep the answer of, and each finished one comes to `observed`.
//!
//! Only title data, each answer reduced to an allowed list of fields (an unknown field is
//! dropped), one file per resource in `<rallyhere folder>\harvested\`, in the layout of the
//! player's own `config\` folder (files.rs's `*_FILE` constants, a folder per API) so that the
//! same validators read both:
//!
//! - `session\template.json`: the templates of `GET /session/v1/template`.
//! - `config\kv.json`: the key-values of `GET /config/v2/kv`.
//! - `session\regions.json`: the regions of `GET /session/v1/regions`, first page, as a list.
//! - `session\instance.json`: the instance's shape, from the instance routes and a session's
//!   `instance`: its keys, every value blanked to its type's empty value (ids, connection
//!   strings and custom data are the session's, and a startup value the host sent can't be
//!   told from a title default), merged with the keys seen before.
//!
//! Sign-in, tokens, inventory, friends, presence, ids and addresses are never kept: the
//! answers of other routes aren't even held (`watches`). curl's status code isn't seen,
//! so an answer is kept only when it has its resource's shape: an error envelope, or a
//! 304's empty body, never replaces a file. The service is not trusted: an answer is
//! bounded (`MAX_BODY`), counts and strings by config.rs's bounds, and a file is validated
//! before it is written and when it is read, written atomically (a temporary file, then a
//! rename) and not rewritten when unchanged.
//!
//! The stand-in reads title data per resource from the player's `config\` folder first, then
//! from these files (`title_data`).

use peerparty_core::sync::traced::Mutex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::config::{self, InstanceDefaults, TitleFile};
use crate::log;
use crate::util::json::Json;

/// Error returned when validating, reading, or writing harvested RallyHere title data.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HarvestError {
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error("larger than {0} KiB")]
    TooLarge(usize),
    #[error("not UTF-8")]
    InvalidUtf8,
    #[error("not JSON")]
    InvalidJson,
    #[error("not an object")]
    NotObject,
    #[error("no templates object")]
    NoTemplatesObject,
    #[error("more than {0} templates")]
    TooManyTemplates(usize),
    #[error("no template validates")]
    NoTemplateValidates,
    #[error("no kvs object")]
    NoKvsObject,
    #[error("more than {0} entries")]
    TooManyEntries(usize),
    #[error("no regions list")]
    NoRegionsList,
    #[error("more than {0} regions")]
    TooManyRegions(usize),
    #[error("no region validates")]
    NoRegionValidates,
    #[error("no instance_startup_params or join_params object")]
    NoInstanceObject,
    #[error("more than {0} startup params")]
    TooManyStartupParams(usize),
    #[error("no folder ({0:?})")]
    CreateDir(std::io::ErrorKind),
    #[error("can't be written ({0:?})")]
    Write(std::io::ErrorKind),
}

/// The largest answer kept, and the largest harvested file.
pub const MAX_BODY: usize = config::MAX_FILE as usize;

/// The harvested folder's name inside the game's RallyHere folder.
const FOLDER: &str = config::HARVESTED_FOLDER;

/// Title-data resource categories harvested from the real RallyHere service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    /// Session templates from `GET /session/v1/template`.
    Templates,
    /// Key-value pairs from `GET /config/v2/kv`.
    Kv,
    /// Region entries from `GET /session/v1/regions`.
    Regions,
    /// Blanked instance parameter shape from instance and session responses.
    Instance,
}

impl Resource {
    /// Returns the relative [`TitleFile`] descriptor for this resource.
    pub fn file(self) -> TitleFile {
        match self {
            Resource::Templates => config::TEMPLATE_FILE,
            Resource::Kv => config::KV_FILE,
            Resource::Regions => config::REGIONS_FILE,
            Resource::Instance => config::INSTANCE_FILE,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Resource::Templates => "templates",
            Resource::Kv => "kv",
            Resource::Regions => "regions",
            Resource::Instance => "instance",
        }
    }
}

/// The routes whose answers hold title data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Templates,
    Kv,
    Regions,
    /// `.../session/{id}/instance`: the answer is the instance.
    Instance,
    /// A session's create, read, change or join: the answer's `instance`.
    Session,
}

impl Route {
    fn resource(self) -> Resource {
        match self {
            Route::Templates => Resource::Templates,
            Route::Kv => Resource::Kv,
            Route::Regions => Resource::Regions,
            Route::Instance | Route::Session => Resource::Instance,
        }
    }

    fn takes(self, method: &str) -> bool {
        match self {
            Route::Templates | Route::Kv | Route::Regions => method == "GET",
            Route::Instance | Route::Session => matches!(method, "GET" | "POST" | "PATCH" | "PUT"),
        }
    }
}

/// The route of a path (with its query), from the path alone: curl may learn the method
/// after the URL.
fn route(path: &str) -> Option<Route> {
    let (bare, query) = path.split_once('?').unwrap_or((path, ""));
    let mut segs = bare.split('/').filter(|s| !s.is_empty());
    let s0 = segs.next()?;
    let s1 = segs.next()?;
    let s2 = segs.next()?;
    let s3 = segs.next();
    let s4 = segs.next();
    let s5 = segs.next();
    if segs.next().is_some() {
        return None;
    }
    match (s0, s1, s2, s3, s4, s5) {
        ("session", "v1", "template", None, None, None) => Some(Route::Templates),
        ("config", "v2", "kv", None, None, None) => Some(Route::Kv),
        // A later page alone would replace the whole list.
        ("session", "v1", "regions", None, None, None) if first_page(query) => Some(Route::Regions),
        ("session", "v1", "session", Some(_), Some("instance"), None) => Some(Route::Instance),
        ("session", "v1", "session", None, None, None)
        | ("session", "v1", "session", Some(_), None, None)
        | ("session", "v1", "session", Some(_), Some("player"), Some("me")) => Some(Route::Session),
        _ => None,
    }
}

fn first_page(query: &str) -> bool {
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .all(|(k, v)| k != "cursor" || v.is_empty() || v == "0")
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    /// For a test on this thread: the one host watched, in official mode, and the folder
    /// harvested into.
    pub static TEST: std::cell::RefCell<Option<(String, PathBuf)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-util"))]
fn test_setup() -> Option<(String, PathBuf)> {
    TEST.with(|t| t.borrow().clone())
}

/// Whether this run harvests: the title's hosts are known and the layer's mode is
/// `official` (its `auto` has no check, so it is LAN). Cheap, as curl asks it for every
/// body option it is given.
pub fn active() -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if test_setup().is_some() {
        return true;
    }
    crate::modes::is_official_mode("rallyhere") && super::has_hosts()
}

/// Whether the answer of a call to `host`'s `path` is held for the harvest.
pub fn watches(host: &str, path: &str) -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if let Some((h, _)) = test_setup() {
        return h == host && route(path).is_some();
    }
    active() && super::is_host(host) && route(path).is_some()
}

/// The folder harvested into.
fn folder() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-util"))]
    if let Some((_, dir)) = test_setup() {
        return Some(dir);
    }
    Some(config::folder()?.join(FOLDER))
}

fn official() -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if test_setup().is_some() {
        return true;
    }
    crate::modes::official("rallyhere")
}

/// A finished call to one of the title's hosts that `watches` held the answer of.
pub fn observed(method: &str, path: &str, answer: &[u8]) {
    observe(official(), folder().as_deref(), method, path, answer);
}

/// `observed`, with the mode and the folder given.
fn observe(official: bool, dir: Option<&Path>, method: &str, path: &str, answer: &[u8]) {
    let Some(dir) = dir.filter(|_| official) else {
        return;
    };
    match filter(method, path, answer) {
        Ok(None) => {}
        Ok(Some((r, v))) => match keep(dir, r, v) {
            Ok(true) => log!(
                "rallyhere: harvested the service's {} into {FOLDER}\\{}",
                r.name(),
                r.file().shown()
            ),
            Ok(false) => {}
            Err(e) => crate::log::throttled_key(("rallyhere harvest write", r.name()), 1, |_| {
                log!("rallyhere: harvested {} not written: {e}", r.name());
            }),
        },
        Err((r, why)) => crate::log::throttled_key(("rallyhere harvest drop", r.name()), 2, |n| {
            log!(
                "rallyhere: a {} answer was not harvested: {why} n={n}",
                r.name()
            );
        }),
    }
}

/// What an answer holds of its resource, reduced and validated: None when the call is no
/// harvested route or method or has no body (a 304), Err (why) when its body doesn't have
/// the resource's shape (an error envelope) or breaks a bound.
pub fn filter(
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Option<(Resource, Json)>, (Resource, HarvestError)> {
    let Some(route) = route(path).filter(|r| r.takes(method)) else {
        return Ok(None);
    };
    let r = route.resource();
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let fail = |why: HarvestError| (r, why);
    if body.len() > MAX_BODY {
        return Err(fail(HarvestError::TooLarge(MAX_BODY / 1024)));
    }
    let text = std::str::from_utf8(body).map_err(|_| fail(HarvestError::InvalidUtf8))?;
    let root = Json::parse(text.trim_start_matches('\u{feff}'))
        .ok_or_else(|| fail(HarvestError::InvalidJson))?;
    if !matches!(root, Json::Obj(_)) {
        return Err(fail(HarvestError::NotObject));
    }
    let value = match route {
        Route::Templates => templates(&root),
        Route::Kv => kv(&root),
        Route::Regions => regions(&root),
        Route::Instance => instance(&root).map(Some),
        // A session without an instance has nothing to give.
        Route::Session => match root.get("instance") {
            Json::Obj(_) => instance(root.get("instance")).map(Some),
            _ => Ok(None),
        },
    };
    value.map(|v| v.map(|v| (r, v))).map_err(fail)
}

/// `v` without its null fields, `depth` objects down: an absent field, to the validators.
fn without_nulls(v: &Json, depth: usize) -> Json {
    match v {
        Json::Obj(pairs) if depth > 0 => Json::Obj(
            pairs
                .iter()
                .filter(|(_, x)| !x.is_null())
                .map(|(k, x)| (k.clone(), without_nulls(x, depth - 1)))
                .collect(),
        ),
        _ => v.clone(),
    }
}

/// A key worth keeping: no note, within the bound.
fn usable_key(k: &str) -> bool {
    !k.is_empty() && !k.starts_with('_') && k.len() <= config::MAX_STR
}

/// `{"templates": {"<type>": {...}}}`: each template reduced to its known fields; one that
/// doesn't validate is left out.
fn templates(root: &Json) -> Result<Option<Json>, HarvestError> {
    let Json::Obj(all) = root.get("templates") else {
        return Err(HarvestError::NoTemplatesObject);
    };
    if all.len() > config::MAX_TEMPLATES {
        return Err(HarvestError::TooManyTemplates(config::MAX_TEMPLATES));
    }
    let mut kept: Vec<(String, Json)> = Vec::new();
    for (name, t) in all.iter().filter(|(k, _)| usable_key(k)) {
        if !kept.iter().any(|(n, _)| n == name)
            && let Ok(t) = config::template(name, &without_nulls(t, 4))
        {
            kept.push((name.clone(), t));
        }
    }
    if kept.is_empty() {
        return if all.is_empty() {
            Ok(None)
        } else {
            Err(HarvestError::NoTemplateValidates)
        };
    }
    let v = Json::Obj(kept);
    config::templates_value(&v)?;
    Ok(Some(v))
}

/// `{"kvs": {...}, "kick_before_hint": ...}`: the string entries of `kvs`
/// within the bounds. A flat object is not taken: an error body (`{"detail": "Not Found"}`)
/// has that shape too.
fn kv(root: &Json) -> Result<Option<Json>, HarvestError> {
    let Json::Obj(pairs) = root.get("kvs") else {
        return Err(HarvestError::NoKvsObject);
    };
    let mut kept: Vec<(String, Json)> = Vec::new();
    for (k, v) in pairs.iter().filter(|(k, _)| usable_key(k)) {
        if let Json::Str(s) = v
            && s.len() <= config::MAX_STR
            && !kept.iter().any(|(n, _)| n == k)
        {
            kept.push((k.clone(), Json::str(s)));
            if kept.len() > config::MAX_KV {
                return Err(HarvestError::TooManyEntries(config::MAX_KV));
            }
        }
    }
    if kept.is_empty() {
        return Ok(None);
    }
    let v = Json::Obj(kept);
    config::kv_value(&v)?;
    Ok(Some(v))
}

/// `{"regions": [...], "cursor": ...}`: each region reduced to its known fields; one that
/// doesn't validate is left out.
fn regions(root: &Json) -> Result<Option<Json>, HarvestError> {
    let Json::Arr(all) = root.get("regions") else {
        return Err(HarvestError::NoRegionsList);
    };
    if all.len() > config::MAX_REGIONS {
        return Err(HarvestError::TooManyRegions(config::MAX_REGIONS));
    }
    let kept: Vec<Json> = all
        .iter()
        .filter_map(|r| config::region(&without_nulls(r, 1)).ok())
        .collect();
    if kept.is_empty() {
        return if all.is_empty() {
            Ok(None)
        } else {
            Err(HarvestError::NoRegionValidates)
        };
    }
    let v = Json::Arr(kept);
    config::regions_value(&v)?;
    Ok(Some(v))
}

/// A key that names a player, a session or an address rather than a field: it holds a
/// UUID or another hex id (16 hex digits or more, dashes aside), an IPv4 address (with
/// or without a port) or an IPv6 one. Such a key would carry one player's data to disk,
/// and keys accumulate across sessions (`merged`).
fn personal_key(k: &str) -> bool {
    let hex_id = k
        .split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
        .any(|t| t.chars().filter(char::is_ascii_hexdigit).count() >= 16);
    let v4 = k
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .any(|t| t.parse::<std::net::Ipv4Addr>().is_ok());
    let v6 = k
        .split(|c: char| !(c.is_ascii_hexdigit() || c == ':' || c == '.'))
        .any(|t| {
            t.matches(':').count() >= 2
                && (t.parse::<std::net::Ipv6Addr>().is_ok()
                    || t.rsplit_once(':')
                        .is_some_and(|(a, _)| a.parse::<std::net::Ipv6Addr>().is_ok()))
        });
    hex_id || v4 || v6
}

/// A key of an instance map worth keeping: `usable_key`, and not `personal_key`.
fn shape_key(k: &str) -> bool {
    usable_key(k) && !personal_key(k)
}

/// An object's keys, each value blanked (`""`), at most `config::MAX_KV`.
fn blank_map(m: &[(String, Json)]) -> Result<Json, HarvestError> {
    if m.len() > config::MAX_KV {
        return Err(HarvestError::TooManyEntries(config::MAX_KV));
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(m.len());
    let mut out: Vec<(String, Json)> = Vec::with_capacity(m.len());
    for (k, _) in m.iter().filter(|(k, _)| shape_key(k)) {
        if seen.insert(k.as_str()) {
            out.push((k.clone(), Json::str("")));
        }
    }
    Ok(Json::Obj(out))
}

/// An instance's shape: the keys of `instance_startup_params` (a string or a map of
/// strings each) and of `join_params` (its three known fields), every value blanked.
fn instance(inst: &Json) -> Result<Json, HarvestError> {
    let mut d = InstanceDefaults::default();
    let startup = inst.get("instance_startup_params");
    let join = inst.get("join_params");
    if !matches!(startup, Json::Obj(_)) && !matches!(join, Json::Obj(_)) {
        return Err(HarvestError::NoInstanceObject);
    }
    if let Json::Obj(p) = startup {
        if p.len() > config::MAX_KV {
            return Err(HarvestError::TooManyStartupParams(config::MAX_KV));
        }
        for (k, v) in p.iter().filter(|(k, _)| shape_key(k)) {
            if d.startup.iter().any(|(n, _)| n == k) {
                continue;
            }
            match v {
                Json::Str(_) => d.startup.push((k.clone(), Json::str(""))),
                Json::Obj(m) => d.startup.push((k.clone(), blank_map(m)?)),
                // A config default is a string or a map of strings: no other type is kept.
                _ => {}
            }
        }
    }
    if let Json::Obj(_) = join {
        for key in ["custom_data", "private_conn_str", "public_conn_str"] {
            match (key, join.get(key)) {
                ("custom_data", Json::Obj(m)) => d.join.push((key.to_string(), blank_map(m)?)),
                (_, Json::Str(_)) if key != "custom_data" => {
                    d.join.push((key.to_string(), Json::str("")));
                }
                _ => {}
            }
        }
    }
    let v = d.to_json();
    config::instance_value(&v)?;
    Ok(v)
}

/// `new` added to `old`: the keys of both, `old`'s first; a map in both gets the keys of both.
fn merged(old: Vec<(String, Json)>, new: Vec<(String, Json)>) -> Vec<(String, Json)> {
    let mut out = old;
    for (k, v) in new {
        match out.iter_mut().find(|(n, _)| *n == k) {
            Some((_, Json::Obj(have))) => {
                if let Json::Obj(more) = v {
                    for (mk, mv) in more {
                        if !have.iter().any(|(n, _)| *n == mk) {
                            have.push((mk, mv));
                        }
                    }
                }
            }
            Some(_) => {}
            None => out.push((k, v)),
        }
    }
    out
}

/// Writes `v` (from `filter`) as `r`'s file in `dir`; an instance shape is merged with the
/// file's. True when the file changed.
pub fn keep(dir: &Path, r: Resource, v: Json) -> Result<bool, HarvestError> {
    // Two calls finishing at once for the same file write one after the other without blocking
    // unrelated config harvests.
    type FileLocks = std::collections::HashMap<std::path::PathBuf, std::sync::Arc<Mutex<()>>>;
    static WRITING: std::sync::OnceLock<Mutex<FileLocks>> = std::sync::OnceLock::new();
    let path = r.file().path(dir);
    let file_lock = {
        let table = WRITING.get_or_init(|| {
            Mutex::new(
                "rallyhere.harvest.writing",
                std::collections::HashMap::new(),
            )
        });
        let mut map = super::lock_sdk(table, "rallyhere.harvest.writing");
        if map.len() > 256 {
            map.retain(|_, lock| std::sync::Arc::strong_count(lock) > 1);
        }
        std::sync::Arc::clone(
            map.entry(path)
                .or_insert_with(|| std::sync::Arc::new(Mutex::new("rallyhere.harvest.file", ()))),
        )
    };
    let _one = super::lock_sdk(&file_lock, "rallyhere.harvest.file");
    let v = if r == Resource::Instance {
        let new = config::instance_value(&v)?;
        let old = match read(dir, r) {
            Ok(Some(old)) => config::instance_value(&old).unwrap_or_default(),
            _ => InstanceDefaults::default(),
        };
        InstanceDefaults {
            startup: merged(old.startup, new.startup),
            join: merged(old.join, new.join),
        }
        .to_json()
    } else {
        v
    };
    validate(r, &v)?;
    let text = v.to_string();
    if text.len() > MAX_BODY {
        return Err(HarvestError::TooLarge(MAX_BODY / 1024));
    }
    write_file(dir, r.file(), &text)
}

fn validate(r: Resource, v: &Json) -> Result<(), HarvestError> {
    match r {
        Resource::Templates => config::templates_value(v).map(drop).map_err(Into::into),
        Resource::Kv => config::kv_value(v).map(drop).map_err(Into::into),
        Resource::Regions => config::regions_value(v).map(drop).map_err(Into::into),
        Resource::Instance => config::instance_value(v).map(drop).map_err(Into::into),
    }
}

/// `text` as `file` under `dir`, through a temporary file renamed over it, unless the file
/// holds it already. True when written.
fn write_file(dir: &Path, file: TitleFile, text: &str) -> Result<bool, HarvestError> {
    let path = file.path(dir);
    if matches!(config::read_text(&path), Ok(Some(have)) if have == text) {
        return Ok(false);
    }
    let folder = dir.join(file.api);
    std::fs::create_dir_all(&folder).map_err(|e| HarvestError::CreateDir(e.kind()))?;
    crate::util::local_store::write_atomic(&path, text.as_bytes())
        .map_err(|e| HarvestError::Write(e.kind()))?;
    Ok(true)
}

/// `r`'s file in `dir`, as JSON: None when there is none, Err when it can't be used.
/// The caller validates it.
fn read(dir: &Path, r: Resource) -> Result<Option<Json>, HarvestError> {
    let Some(text) = config::read_text(&r.file().path(dir))? else {
        return Ok(None);
    };
    Json::parse(text.trim_start_matches('\u{feff}'))
        .map(Some)
        .ok_or(HarvestError::Config(config::ConfigError::InvalidJson))
}

/// The title data the stand-in serves.
#[derive(Debug, Default, PartialEq)]
pub struct TitleData {
    pub templates: Vec<(String, Json)>,
    pub kv: Vec<(String, String)>,
    /// Empty: the stand-in's own one region.
    pub regions: Vec<Json>,
    pub instance: InstanceDefaults,
}

/// Per resource, the first of `layers` (a folder, and its name for the log) that has a valid
/// file for it, else nothing. A file that is refused (too big, not valid) counts as absent,
/// with a log line. The log names the file each resource comes from.
pub fn resolve(layers: &[(Option<&Path>, &str)]) -> TitleData {
    fn pick<T>(
        r: Resource,
        layers: &[(Option<&Path>, &str)],
        typed: impl Fn(&Json) -> Result<T, config::ConfigError>,
        nothing: T,
    ) -> T {
        for (dir, from) in layers {
            let Some(dir) = dir else { continue };
            match read(dir, r)
                .and_then(|v| v.map(|v| typed(&v).map_err(HarvestError::from)).transpose())
            {
                Ok(Some(t)) => {
                    log!("rallyhere: {} from {from}\\{}", r.name(), r.file().shown());
                    return t;
                }
                Ok(None) => {}
                Err(e) => log!("rallyhere: {from}\\{} ignored: {e}", r.file().shown()),
            }
        }
        nothing
    }
    TitleData {
        templates: pick(
            Resource::Templates,
            layers,
            config::templates_value,
            Vec::new(),
        ),
        kv: pick(Resource::Kv, layers, config::kv_value, Vec::new()),
        regions: pick(Resource::Regions, layers, config::regions_value, Vec::new()),
        instance: pick(
            Resource::Instance,
            layers,
            config::instance_value,
            InstanceDefaults::default(),
        ),
    }
}

/// The title data of this run, settled at first use: per resource, the player's `config\`
/// folder, then their `harvested\` one.
pub fn title_data() -> &'static TitleData {
    static DATA: OnceLock<TitleData> = OnceLock::new();
    DATA.get_or_init(|| {
        let local = config::folder();
        let mine = local.as_ref().map(|d| d.join(config::CONFIG_FOLDER));
        let harvested = local.as_ref().map(|d| d.join(FOLDER));
        resolve(&[(mine.as_deref(), "config"), (harvested.as_deref(), FOLDER)])
    })
}

#[cfg(test)]
mod tests;
