//! A game's RallyHere data files: its `config.json` (the title's hosts), and one file per
//! resource the stand-in answers (the `*_FILE` constants), each in a folder named after the
//! API that answers it: `config\session\template.json` for `GET /session/v1/template`, and
//! so on. The player writes them in the game's `config\` folder; official mode keeps what
//! the real service answered in the same layout under `harvested\`. The hook reads them
//! with these checks.
//!
//! The files are untrusted: at most `MAX_FILE` bytes, bounded counts and strings, and any
//! wrong type refuses the whole file. Unknown keys and keys starting with `_` (notes) are
//! ignored.

use std::collections::HashSet;

use crate::util::json::Json;

/// Validation or I/O error returned while reading or parsing RallyHere config files.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// Opening the config file failed.
    #[error("can't be opened ({0:?})")]
    Open(std::io::ErrorKind),
    /// Reading the config file failed.
    #[error("can't be read ({0:?})")]
    Read(std::io::ErrorKind),
    /// File exceeded the maximum allowed size in bytes (reported in KiB).
    #[error("is larger than {0} KiB")]
    FileTooLarge(u64),
    /// File contents were not valid UTF-8.
    #[error("isn't UTF-8 text")]
    InvalidUtf8,
    /// File contents were not valid JSON or exceeded the nesting limit.
    #[error("isn't valid JSON (or nests too deeply)")]
    InvalidJson,
    /// Top-level JSON value was not an object.
    #[error("isn't a JSON object")]
    NotObject,
    /// A specific field failed validation.
    #[error("{what}: {msg}")]
    Field {
        /// Dotted field path or section name.
        what: String,
        /// Human-readable validation failure reason.
        msg: String,
    },
}

impl ConfigError {
    fn field(what: impl Into<String>, msg: impl Into<String>) -> Self {
        ConfigError::Field {
            what: what.into(),
            msg: msg.into(),
        }
    }
}

/// Maximum size in bytes of a RallyHere config or harvested JSON file.
pub const MAX_FILE: u64 = 256 * 1024;
/// Maximum number of RallyHere hostnames allowed in `config.json`.
pub const MAX_HOSTS: usize = 16;
/// Maximum number of session templates allowed in `template.json`.
pub const MAX_TEMPLATES: usize = 64;
/// Maximum number of entries allowed in `kv.json` or an instance map.
pub const MAX_KV: usize = 256;
/// The most platforms one template names.
pub const MAX_PLATFORMS: usize = 16;
/// The longest string anywhere in the file, keys included.
pub const MAX_STR: usize = 1024;
/// The most regions a region list holds.
pub const MAX_REGIONS: usize = 64;
/// The largest `sort_order` of a region, either way.
const MAX_SORT: i64 = 1_000_000;

/// The folder of a game's title data files, beside its config.json.
pub const CONFIG_FOLDER: &str = "config";
/// The folder official mode keeps the real service's answers in, in the same layout.
pub const HARVESTED_FOLDER: &str = "harvested";

/// A title data file: the folder named after its API, and the file's name in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleFile {
    /// API folder name (for example, `"session"` or `"config"`).
    pub api: &'static str,
    /// JSON file name within the API folder (for example, `"template.json"`).
    pub name: &'static str,
}

impl TitleFile {
    /// Its path under `dir`.
    pub fn path(self, dir: &std::path::Path) -> std::path::PathBuf {
        dir.join(self.api).join(self.name)
    }

    /// As the log names it, `\`-separated.
    pub fn shown(self) -> String {
        format!("{}\\{}", self.api, self.name)
    }
}

/// `GET /session/v1/template`: the session templates by session type (`templates_value`).
pub const TEMPLATE_FILE: TitleFile = TitleFile {
    api: "session",
    name: "template.json",
};
/// `GET /config/v2/kv`: the key-values (`kv_value`).
pub const KV_FILE: TitleFile = TitleFile {
    api: "config",
    name: "kv.json",
};
/// `GET /session/v1/regions`: the region list (`regions_value`).
pub const REGIONS_FILE: TitleFile = TitleFile {
    api: "session",
    name: "regions.json",
};
/// A session's instance: its fields' defaults (`instance_value`).
pub const INSTANCE_FILE: TitleFile = TitleFile {
    api: "session",
    name: "instance.json",
};

/// The keys config.json had for title data before it moved to its own files: still there,
/// they are not read, and the log says where each goes now.
pub const MOVED_KEYS: [(&str, TitleFile); 3] = [
    ("templates", TEMPLATE_FILE),
    ("kv", KV_FILE),
    ("instance", INSTANCE_FILE),
];

/// Parsed contents of a game's RallyHere `config.json`.
#[derive(Debug, Default, PartialEq)]
pub struct Config {
    /// Normalized (`normalize`), without duplicates.
    pub hosts: Vec<String>,
    /// `MOVED_KEYS` the file still has: not read.
    pub moved: Vec<(&'static str, TitleFile)>,
}

/// The defaults of an instance's `instance_startup_params` and `join_params`, as validated
/// JSON values (a string, or an object of strings).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstanceDefaults {
    /// Default key-value entries for `instance_startup_params`.
    pub startup: Vec<(String, Json)>,
    /// Default key-value entries for `join_params`.
    pub join: Vec<(String, Json)>,
}

impl InstanceDefaults {
    /// As `session\instance.json` writes it (an object left out when it has nothing).
    pub fn to_json(&self) -> Json {
        let mut out = Vec::new();
        if !self.startup.is_empty() {
            out.push((
                "instance_startup_params".to_string(),
                Json::Obj(self.startup.clone()),
            ));
        }
        if !self.join.is_empty() {
            out.push(("join_params".to_string(), Json::Obj(self.join.clone())));
        }
        Json::Obj(out)
    }
}

/// A host as compared: no port, no trailing dot, lowercase.
pub fn normalize(host: &str) -> String {
    host.trim()
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Parses and validates a RallyHere `config.json` document.
pub fn parse(text: &str) -> Result<Config, ConfigError> {
    let root = Json::parse(text.trim_start_matches('\u{feff}')).ok_or(ConfigError::InvalidJson)?;
    if !matches!(root, Json::Obj(_)) {
        return Err(ConfigError::NotObject);
    }
    let mut c = Config::default();
    if let Some(v) = field(&root, "hosts") {
        let Json::Arr(items) = v else {
            return Err(ConfigError::field("hosts", "expected a list of strings"));
        };
        if items.len() > MAX_HOSTS {
            return Err(ConfigError::field(
                "hosts",
                format!("more than {MAX_HOSTS} entries"),
            ));
        }
        for h in items {
            let h = string(h, "hosts")?;
            let h = normalize(h);
            if !h.is_empty() && !c.hosts.contains(&h) {
                c.hosts.push(h);
            }
        }
    }
    c.moved = MOVED_KEYS
        .into_iter()
        .filter(|(k, _)| field(&root, k).is_some())
        .collect();
    Ok(c)
}

/// The `templates` section: session type to its template, each validated.
pub fn templates_value(v: &Json) -> Result<Vec<(String, Json)>, ConfigError> {
    let Json::Obj(pairs) = v else {
        return Err(ConfigError::field("templates", "expected an object"));
    };
    let mut out: Vec<(String, Json)> = Vec::new();
    for (name, t) in pairs.iter().filter(|(k, _)| !k.starts_with('_')) {
        if out.len() >= MAX_TEMPLATES {
            return Err(ConfigError::field(
                "templates",
                format!("more than {MAX_TEMPLATES} entries"),
            ));
        }
        bounded(name, "templates")?;
        if out.iter().any(|(n, _)| n == name) {
            continue;
        }
        out.push((name.clone(), template(name, t)?));
    }
    Ok(out)
}

/// The `kv` section: an object of strings.
pub fn kv_value(v: &Json) -> Result<Vec<(String, String)>, ConfigError> {
    string_map(v, "kv", MAX_KV)
}

/// A region list, as `GET /session/v1/regions` answers it: at most `MAX_REGIONS`, each
/// checked by `region`.
pub fn regions_value(v: &Json) -> Result<Vec<Json>, ConfigError> {
    let Json::Arr(items) = v else {
        return Err(ConfigError::field("regions", "expected a list"));
    };
    if items.len() > MAX_REGIONS {
        return Err(ConfigError::field(
            "regions",
            format!("more than {MAX_REGIONS} entries"),
        ));
    }
    items.iter().map(region).collect()
}

/// One region: `region_id` (a string, required), `sort_order` (a whole number),
/// `custom_only` (true or false) and `description` (a string); only these fields are kept.
pub fn region(v: &Json) -> Result<Json, ConfigError> {
    let Json::Obj(_) = v else {
        return Err(ConfigError::field("regions", "expected objects"));
    };
    let id = field(v, "region_id")
        .ok_or_else(|| ConfigError::field("regions", "a region has no region_id"))?;
    let id = string(id, "regions.region_id")?;
    if id.is_empty() {
        return Err(ConfigError::field("regions.region_id", "empty"));
    }
    let mut out = vec![("region_id".to_string(), Json::str(id))];
    if let Some(n) = field(v, "sort_order") {
        let n = n
            .as_i64()
            .filter(|n| (-MAX_SORT..=MAX_SORT).contains(n))
            .ok_or_else(|| {
                ConfigError::field(
                    "regions.sort_order",
                    format!("expected a whole number from -{MAX_SORT} to {MAX_SORT}"),
                )
            })?;
        out.push(("sort_order".to_string(), Json::int(n)));
    }
    if let Some(b) = field(v, "custom_only") {
        out.push((
            "custom_only".to_string(),
            Json::Bool(b.as_bool().ok_or_else(|| {
                ConfigError::field("regions.custom_only", "expected true or false")
            })?),
        ));
    }
    if let Some(d) = field(v, "description") {
        out.push((
            "description".to_string(),
            Json::str(string(d, "regions.description")?),
        ));
    }
    Ok(Json::Obj(out))
}

/// The `instance` section: each field's default, validated.
pub fn instance_value(v: &Json) -> Result<InstanceDefaults, ConfigError> {
    let Json::Obj(_) = v else {
        return Err(ConfigError::field("instance", "expected an object"));
    };
    let mut d = InstanceDefaults::default();
    if let Some(p) = field(v, "instance_startup_params") {
        const WHAT: &str = "instance.instance_startup_params";
        let Json::Obj(pairs) = p else {
            return Err(ConfigError::field(WHAT, "expected an object"));
        };
        for (k, x) in pairs.iter().filter(|(k, _)| !k.starts_with('_')) {
            if d.startup.len() >= MAX_KV {
                return Err(ConfigError::field(
                    WHAT,
                    format!("more than {MAX_KV} entries"),
                ));
            }
            bounded(k, WHAT)?;
            if d.startup.iter().any(|(n, _)| n == k) {
                continue;
            }
            let value = match x {
                Json::Str(_) => Json::str(string(x, WHAT)?),
                _ => string_map_json(x, WHAT)?,
            };
            d.startup.push((k.clone(), value));
        }
    }
    if let Some(p) = field(v, "join_params") {
        let Json::Obj(_) = p else {
            return Err(ConfigError::field(
                "instance.join_params",
                "expected an object",
            ));
        };
        for key in ["custom_data", "private_conn_str", "public_conn_str"] {
            let what = format!("instance.join_params.{key}");
            match field(p, key) {
                None => {}
                Some(x) if key == "custom_data" => {
                    d.join.push((key.to_string(), string_map_json(x, &what)?))
                }
                Some(x) => d.join.push((key.to_string(), Json::str(string(x, &what)?))),
            }
        }
    }
    Ok(d)
}

/// A key of an object, when present (a null is present: a type error for its reader).
fn field<'a>(o: &'a Json, key: &str) -> Option<&'a Json> {
    o.as_obj().iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn bounded(s: &str, what: &str) -> Result<(), ConfigError> {
    if s.len() > MAX_STR {
        return Err(ConfigError::field(
            what,
            format!("a string is longer than {MAX_STR} bytes"),
        ));
    }
    Ok(())
}

fn string<'a>(v: &'a Json, what: &str) -> Result<&'a str, ConfigError> {
    let s = v
        .as_str()
        .ok_or_else(|| ConfigError::field(what, "expected a string"))?;
    bounded(s, what)?;
    Ok(s)
}

/// An object whose values are all strings, without its notes, at most `max` entries.
fn string_map(v: &Json, what: &str, max: usize) -> Result<Vec<(String, String)>, ConfigError> {
    let Json::Obj(pairs) = v else {
        return Err(ConfigError::field(what, "expected an object of strings"));
    };
    let cap = pairs.len().min(max);
    let mut seen: HashSet<&str> = HashSet::with_capacity(cap);
    let mut out: Vec<(String, String)> = Vec::with_capacity(cap);
    for (k, s) in pairs.iter().filter(|(k, _)| !k.starts_with('_')) {
        if out.len() >= max {
            return Err(ConfigError::field(what, format!("more than {max} entries")));
        }
        bounded(k, what)?;
        let s = string(s, what)?;
        if seen.insert(k.as_str()) {
            out.push((k.clone(), s.to_string()));
        }
    }
    Ok(out)
}

fn string_map_json(v: &Json, what: &str) -> Result<Json, ConfigError> {
    Ok(Json::Obj(
        string_map(v, what, MAX_KV)?
            .into_iter()
            .map(|(k, s)| (k, Json::Str(s)))
            .collect(),
    ))
}

const BOOLS: &[&str] = &[
    "can_join_matchmaking",
    "can_be_created_by_players_directly",
    "joinable",
    "attempt_auto_join",
    "default_public",
    "auto_add_to_browser",
    "can_be_added_to_server_browser",
    "keep_alive_on_empty",
    "can_change_own_team",
    "notify_on_reservation",
];
const STRINGS: &[&str] = &[
    "session_type",
    "engine_session_type",
    "auto_startup_instance_template_id",
];
const INTS: &[&str] = &["min_session_count", "num_teams", "players_per_team"];
const STRING_MAPS: &[&str] = &["auto_browser_params", "custom_data"];
const VISIBILITY: &[&str] = &[
    "player_visibility",
    "admin_player_visibility",
    "player_notification_frequency",
    "admin_player_notification_frequency",
];
const VISIBILITY_VALUES: &[&str] = &["ALL", "TEAM", "SELF", "NONE"];
const MAX_INT: i64 = 1_000_000;

/// One template checked field by field; only its known fields are kept.
pub fn template(name: &str, t: &Json) -> Result<Json, ConfigError> {
    let what = format!("templates.{name}");
    let Json::Obj(_) = t else {
        return Err(ConfigError::field(what, "expected an object"));
    };
    let mut out: Vec<(String, Json)> = Vec::new();
    for key in BOOLS {
        if let Some(v) = field(t, key) {
            out.push((
                key.to_string(),
                Json::Bool(v.as_bool().ok_or_else(|| {
                    ConfigError::field(format!("{what}.{key}"), "expected true or false")
                })?),
            ));
        }
    }
    for key in STRINGS {
        if let Some(v) = field(t, key) {
            out.push((
                key.to_string(),
                Json::str(string(v, &format!("{what}.{key}"))?),
            ));
        }
    }
    for key in INTS {
        if let Some(v) = field(t, key) {
            let n = v
                .as_i64()
                .filter(|n| (0..=MAX_INT).contains(n))
                .ok_or_else(|| {
                    ConfigError::field(
                        format!("{what}.{key}"),
                        format!("expected a whole number from 0 to {MAX_INT}"),
                    )
                })?;
            out.push((key.to_string(), Json::int(n)));
        }
    }
    for key in STRING_MAPS {
        if let Some(v) = field(t, key) {
            out.push((
                key.to_string(),
                string_map_json(v, &format!("{what}.{key}"))?,
            ));
        }
    }
    for key in VISIBILITY {
        if let Some(v) = field(t, key) {
            let s = string(v, &format!("{what}.{key}"))?;
            if !VISIBILITY_VALUES.contains(&s) {
                return Err(ConfigError::field(
                    format!("{what}.{key}"),
                    "expected ALL, TEAM, SELF or NONE",
                ));
            }
            out.push((key.to_string(), Json::str(s)));
        }
    }
    if let Some(v) = field(t, "platform_templates") {
        let Json::Obj(pairs) = v else {
            return Err(ConfigError::field(
                format!("{what}.platform_templates"),
                "expected an object",
            ));
        };
        let pairs: Vec<&(String, Json)> =
            pairs.iter().filter(|(k, _)| !k.starts_with('_')).collect();
        if pairs.len() > MAX_PLATFORMS {
            return Err(ConfigError::field(
                format!("{what}.platform_templates"),
                format!("more than {MAX_PLATFORMS} entries"),
            ));
        }
        let mut platforms = Vec::new();
        for (p, pt) in pairs {
            bounded(p, &what)?;
            platforms.push((
                p.clone(),
                platform_template(&format!("{what}.platform_templates.{p}"), pt)?,
            ));
        }
        out.push(("platform_templates".into(), Json::Obj(platforms)));
    }
    if let Some(v) = field(t, "auto_startup_params") {
        let at = format!("{what}.auto_startup_params");
        let Json::Obj(_) = v else {
            return Err(ConfigError::field(at, "expected an object"));
        };
        let mut params = Vec::new();
        for key in ["map", "mode", "misc_params"] {
            if let Some(s) = field(v, key) {
                params.push((
                    key.to_string(),
                    Json::str(string(s, &format!("{at}.{key}"))?),
                ));
            }
        }
        if let Some(m) = field(v, "custom_data") {
            params.push((
                "custom_data".to_string(),
                string_map_json(m, &format!("{at}.custom_data"))?,
            ));
        }
        out.push(("auto_startup_params".into(), Json::Obj(params)));
    }
    Ok(Json::Obj(out))
}

fn platform_template(what: &str, v: &Json) -> Result<Json, ConfigError> {
    let Json::Obj(_) = v else {
        return Err(ConfigError::field(what, "expected an object"));
    };
    let mut out = Vec::new();
    for key in ["platform", "platform_session_type"] {
        if let Some(s) = field(v, key) {
            out.push((
                key.to_string(),
                Json::str(string(s, &format!("{what}.{key}"))?),
            ));
        }
    }
    for key in ["platform_id", "max_players"] {
        if let Some(n) = field(v, key) {
            let n = n
                .as_i64()
                .filter(|n| (0..=MAX_INT).contains(n))
                .ok_or_else(|| {
                    ConfigError::field(
                        format!("{what}.{key}"),
                        format!("expected a whole number from 0 to {MAX_INT}"),
                    )
                })?;
            out.push((key.to_string(), Json::int(n)));
        }
    }
    if let Some(m) = field(v, "custom_data") {
        out.push((
            "custom_data".to_string(),
            string_map_json(m, &format!("{what}.custom_data"))?,
        ));
    }
    Ok(Json::Obj(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_map_dedups_preserves_order_and_skips_notes() {
        let input = Json::Obj(vec![
            ("_note".into(), Json::str("skip")),
            ("b".into(), Json::str("first_b")),
            ("a".into(), Json::str("first_a")),
            ("b".into(), Json::str("second_b")),
            ("_tail".into(), Json::str("skip")),
            ("c".into(), Json::str("first_c")),
            ("a".into(), Json::str("second_a")),
        ]);
        let res = string_map(&input, "test", MAX_KV);
        assert_eq!(
            res,
            Ok(vec![
                ("b".into(), "first_b".into()),
                ("a".into(), "first_a".into()),
                ("c".into(), "first_c".into()),
            ])
        );
    }

    #[test]
    fn string_map_enforces_max_kv_cap() {
        let exact_pairs: Vec<(String, Json)> = (0..MAX_KV)
            .map(|i| (format!("k{i}"), Json::str("v")))
            .collect();
        let exact = Json::Obj(exact_pairs.clone());
        let ok = string_map(&exact, "test", MAX_KV);
        assert_eq!(ok.as_ref().map(Vec::len), Ok(MAX_KV));

        let mut dup_over_pairs = exact_pairs.clone();
        dup_over_pairs.push(("k0".into(), Json::str("dup")));
        let dup_over = Json::Obj(dup_over_pairs);
        assert!(string_map(&dup_over, "test", MAX_KV).is_err());

        let mut unique_over_pairs = exact_pairs;
        unique_over_pairs.push((format!("k{MAX_KV}"), Json::str("v")));
        let unique_over = Json::Obj(unique_over_pairs);
        assert!(string_map(&unique_over, "test", MAX_KV).is_err());
    }
}
