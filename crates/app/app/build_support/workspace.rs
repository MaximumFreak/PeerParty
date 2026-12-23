use std::collections::{BTreeSet, HashMap};
use std::env;
use std::path::Path;
use std::process::Command;

use super::{no_window, normalized};

const ROOT_WATCH_FILES: &[&str] = &[
    "vendor",
    "Cargo.toml",
    "Cargo.lock",
    ".cargo/config.toml",
    "rust-toolchain.toml",
];

const MAX_JSON_DEPTH: usize = 64;

/// Emits `cargo:rerun-if-changed` directives for everything the hook DLLs are built from:
/// the transitive non-dev workspace dependency closure of `peerparty_hook` plus
/// workspace-level build inputs.
///
/// Excludes the launcher's own sources and `core`'s integration tests or examples so
/// edits there do not rerun the nested x64/x86 hook build.
pub fn emit_hook_rerun_directives(root: &Path) {
    for member in workspace_hook_crates(root) {
        let dir = root.join(&member);
        println!("cargo:rerun-if-changed={}", dir.join("src").display());
        let build_rs = dir.join("build.rs");
        if build_rs.is_file() {
            println!("cargo:rerun-if-changed={}", build_rs.display());
        }
        println!(
            "cargo:rerun-if-changed={}",
            dir.join("Cargo.toml").display()
        );
    }
    for rel in ROOT_WATCH_FILES {
        let path = root.join(rel);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// Queries `cargo metadata --format-version 1 --no-deps --offline` and returns the
/// exact transitive non-dev workspace dependency closure of `hook` (mirroring
/// `tools/workspace_graph.py`).
///
/// `--no-deps --offline` reads only workspace manifests without touching `target/` or
/// `Cargo.lock`, so it does not contend with the outer Cargo build lock.
fn workspace_hook_crates(root: &Path) -> Vec<String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let manifest = root.join("Cargo.toml");
    let mut cmd = Command::new(&cargo);
    no_window(&mut cmd);
    let output = cmd
        .current_dir(root)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--manifest-path",
        ])
        .arg(&manifest)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .output()
        .unwrap_or_else(|e| panic!("running cargo metadata for {}: {e}", manifest.display()));
    assert!(
        output.status.success(),
        "cargo metadata failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)
        .unwrap_or_else(|e| panic!("cargo metadata produced invalid UTF-8: {e}"));
    let crates = parse_hook_crates_from_metadata(&stdout, root)
        .unwrap_or_else(|e| panic!("parsing cargo metadata for {}: {e}", manifest.display()));
    assert!(
        !crates.is_empty(),
        "no transitive hook workspace members found in {}",
        manifest.display()
    );
    crates
}

fn parse_hook_crates_from_metadata(
    json: &str,
    fallback_root: &Path,
) -> Result<Vec<String>, String> {
    let root_val = parse_json(json)?;
    let ws_root = root_val
        .get("workspace_root")
        .and_then(JsonValue::as_str)
        .map(Path::new)
        .unwrap_or(fallback_root);
    let norm_root = normalized(ws_root);

    let packages = root_val
        .get("packages")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "cargo metadata missing packages array".to_string())?;

    let mut member_deps: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut name_to_rel: HashMap<String, String> = HashMap::new();

    for pkg in packages {
        let name = pkg
            .get("name")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "cargo metadata package missing name".to_string())?;
        let manifest_path = pkg
            .get("manifest_path")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("cargo metadata package {name} missing manifest_path"))?;
        let pkg_dir = Path::new(manifest_path)
            .parent()
            .ok_or_else(|| format!("manifest_path has no parent: {manifest_path}"))?;
        let Some(rel_dir) = relative_posix(&norm_root, &normalized(pkg_dir)) else {
            continue;
        };

        let mut deps = Vec::new();
        if let Some(raw_deps) = pkg.get("dependencies").and_then(JsonValue::as_array) {
            for dep in raw_deps {
                if dep.get("kind").and_then(JsonValue::as_str) == Some("dev") {
                    continue;
                }
                let Some(dep_path) = dep.get("path").and_then(JsonValue::as_str) else {
                    continue;
                };
                let dep_name = dep
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_string();
                deps.push((dep_name, dep_path.to_string()));
            }
        }
        name_to_rel.insert(name.to_string(), rel_dir.clone());
        member_deps.insert(rel_dir, deps);
    }

    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut queue: Vec<String> = Vec::new();
    if member_deps.contains_key("hook") {
        queue.push("hook".to_string());
    } else if let Some(rel) = name_to_rel.get("peerparty_hook") {
        queue.push(rel.clone());
    }

    while let Some(member) = queue.pop() {
        if !seen.insert(member.clone()) {
            continue;
        }
        let Some(deps) = member_deps.get(&member) else {
            continue;
        };
        for (dep_name, dep_path) in deps {
            let resolved = relative_posix(&norm_root, &normalized(Path::new(dep_path)))
                .filter(|rel| member_deps.contains_key(rel))
                .or_else(|| name_to_rel.get(dep_name).cloned());
            if let Some(dep_member) = resolved
                && !seen.contains(&dep_member)
            {
                queue.push(dep_member);
            }
        }
    }

    Ok(seen.into_iter().collect())
}

fn relative_posix(norm_root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(norm_root).ok()?;
    let posix = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/");
    (!posix.is_empty()).then_some(posix)
}

enum JsonValue {
    Other,
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

fn parse_json(src: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser { src, pos: 0 };
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.src.len() {
        return Err(format!("trailing JSON data at byte {}", parser.pos));
    }
    Ok(value)
}

struct JsonParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn bytes(&self) -> &'a [u8] {
        self.src.as_bytes()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.consume_literal(b"true").map(|()| JsonValue::Other),
            Some(b'f') => self.consume_literal(b"false").map(|()| JsonValue::Other),
            Some(b'n') => self.consume_literal(b"null").map(|()| JsonValue::Other),
            Some(b'-' | b'0'..=b'9') => self.consume_number().map(|()| JsonValue::Other),
            Some(b) => Err(format!(
                "unexpected JSON byte 0x{b:02x} at offset {}",
                self.pos
            )),
            None => Err("unexpected end of JSON input".to_string()),
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at offset {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at offset {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        let mut chunk_start = self.pos;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    out.push_str(&self.src[chunk_start..self.pos]);
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    out.push_str(&self.src[chunk_start..self.pos]);
                    self.pos += 1;
                    let esc = self
                        .peek()
                        .ok_or_else(|| "unterminated JSON escape".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if !self.bytes()[self.pos..].starts_with(b"\\u") {
                                    return Err("unpaired UTF-16 high surrogate".to_string());
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("invalid UTF-16 low surrogate".to_string());
                                }
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                let ch = char::from_u32(cp)
                                    .ok_or_else(|| "invalid Unicode scalar value".to_string())?;
                                out.push(ch);
                            } else {
                                let ch = char::from_u32(code as u32)
                                    .ok_or_else(|| "invalid Unicode escape".to_string())?;
                                out.push(ch);
                            }
                        }
                        other => {
                            return Err(format!("invalid JSON escape '\\{}'", other as char));
                        }
                    }
                    chunk_start = self.pos;
                }
                0x00..=0x1F => {
                    return Err(format!(
                        "unescaped control character in JSON string at offset {}",
                        self.pos
                    ));
                }
                _ => self.pos += 1,
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .src
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "truncated \\u escape".to_string())?;
        let val =
            u16::from_str_radix(slice, 16).map_err(|_| format!("invalid \\u escape: {slice}"))?;
        self.pos += 4;
        Ok(val)
    }

    fn consume_literal(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes()[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("invalid JSON literal at offset {}", self.pos))
        }
    }

    fn consume_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid JSON number at offset {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid JSON fraction at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid JSON exponent at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }
}
