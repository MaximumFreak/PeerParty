#!/usr/bin/env python3
"""Golden BaaS SDK hook crate scaffolder for PeerParty.

Generates a `#![forbid(unsafe_code)]` workspace crate (`hook_<slug>/`) following
the modern extracted BaaS hook layout (`hook_colyseus`, `hook_accelbyte`) with
the shared `peerparty_hook_rt::conformance` HTTP test harness, and prints the
exact wiring checklist for the rest of the workspace.

Usage:
    python3 tools/new_sdk.py --name example --display "Example SDK" --dry-run
    python3 tools/new_sdk.py --name example --display "Example SDK"
    python3 tools/new_sdk.py --name example --display "Example SDK" --wire
"""

from __future__ import annotations

import argparse
import pathlib
import re
import sys

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

from workspace_graph import ROOT_DEFAULT  # noqa: E402
SLUG_RE = re.compile(r"^[a-z][a-z0-9_]*$")


def validate_slug(slug: str) -> str:
    """Validate that `slug` is a safe lowercase Rust identifier."""
    norm = slug.strip()
    if not SLUG_RE.fullmatch(norm):
        raise ValueError(
            f"invalid SDK slug {slug!r}: must match ^[a-z][a-z0-9_]*$"
        )
    if norm.startswith("hook_"):
        raise ValueError(
            f"invalid SDK slug {slug!r}: omit the 'hook_' prefix (e.g. 'example')"
        )
    return norm


def to_pascal_case(slug: str) -> str:
    return "".join(part.capitalize() for part in slug.split("_") if part)


def render_files(slug: str, display: str) -> dict[str, str]:
    """Return mapping of repo-relative file path -> generated content."""
    crate_dir = f"crates/hooks/hook_{slug}"
    pascal = to_pascal_case(slug)
    domain = f"{slug.replace('_', '-')}.example.test"

    cargo_toml = f"""[package]
name = "peerparty_hook_{slug}"
description = "{display} local LAN stand-in extracted from peerparty_hook"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
publish = false

[dependencies]
peerparty_base = {{ path = "../../core/base" }}
peerparty_hook_rt = {{ path = "../hook_rt" }}
# Add peerparty_core or peerparty_protocol when needed.

[dev-dependencies]
peerparty_hook_rt = {{ path = "../hook_rt", features = ["test-util"] }}

[lints]
workspace = true
"""

    lib_rs = f"""//! {display} local LAN stand-in.

#![forbid(unsafe_code)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

mod {slug};
pub use {slug}::{{SESSION_NS, cert_names, config as sdk_config, handle, redirect, wanted}};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
"""

    mod_rs = f"""//! {display} stand-in module layout matching extracted BaaS hook crates.

pub mod config;
pub mod http;
pub(crate) mod state;

#[cfg(test)]
mod tests;

pub use http::handle;

/// PeerParty LAN lobby namespace for {display} sessions.
pub const SESSION_NS: &str = "{slug}.session";

/// Wildcard SANs covering {display} hosts plus any configured custom hosts.
pub fn cert_names() -> Vec<&'static str> {{
    let mut names = vec!["{domain}", "*.{domain}"];
    for host in config::custom_hosts() {{
        if !names.contains(&host.as_str()) {{
            names.push(host.as_str());
        }}
    }}
    names
}}

/// Whether the {display} stand-in should activate early for this game.
pub fn wanted() -> bool {{
    if !crate::net::enabled() || crate::net::skip("{slug}") || crate::config::modes::official("{slug}") {{
        return false;
    }}
    !config::custom_hosts().is_empty() || config::sdk_detected()
}}

/// Redirects {display} hosts to PeerParty's local loopback HTTPS server.
pub fn redirect(host: &str) -> Option<String> {{
    if !crate::net::enabled()
        || crate::net::skip("{slug}")
        || crate::config::modes::official("{slug}")
        || !config::is_host(host)
    {{
        return None;
    }}
    let ip = crate::https::server()?;
    Some(ip.to_string())
}}
"""

    config_rs = f"""//! Host configuration and SDK detection for the {display} stand-in.

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::util::baas::{{self, HostRules}};
use crate::util::local_store;

pub use crate::util::baas::{{
    MAX_CONFIG_BYTES, MAX_HOSTS, matches_pattern, normalize_host, parse_config_hosts,
    sanitize_pattern,
}};

/// Built-in {display} apex hosts and suffixes. Update before shipping.
const HOST_RULES: HostRules<'static> = HostRules {{
    apexes: &["{domain}"],
    suffixes: &[".{domain}"],
    excluded: &[],
}};

/// Directory holding this game's {display} config (`config.json`).
pub fn store_dir() -> Option<PathBuf> {{
    local_store::game_dir("{slug}")
}}

/// Custom hosts from env / `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {{
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {{
        let dir = store_dir();
        baas::load_custom_hosts(&[], dir.as_deref())
    }})
}}

/// Whether `host` belongs to {display} or configured custom hosts.
pub fn is_host_with(host: &str, custom: &[String]) -> bool {{
    HOST_RULES.matches(host, custom)
}}

/// Whether `host` is a {display} host for this process.
pub fn is_host(host: &str) -> bool {{
    is_host_with(host, custom_hosts()) || crate::https::learn::is_learned("{slug}", host)
}}

/// Marker-based SDK detection stub; wire `DetectedSdk::{pascal}` once added to `protocol/src/detect.rs`.
pub fn sdk_detected() -> bool {{
    false
}}
"""

    state_rs = f"""//! Traced in-memory session state for the {display} stand-in.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use peerparty_base::sync::traced::Mutex;

use crate::sys::lock_order::{{LockLevel, lock_ordered}};

#[derive(Default)]
pub(crate) struct {pascal}State {{
    pub(crate) sessions: BTreeMap<String, String>,
}}

fn init_state() -> Mutex<{pascal}State> {{
    Mutex::new("{slug}.state", {pascal}State::default())
}}

static STATE: LazyLock<Mutex<{pascal}State>> = LazyLock::new(init_state);

pub(crate) fn session_count() -> usize {{
    lock_ordered(&*STATE, LockLevel::SdkState, "{slug}.state")
        .sessions
        .len()
}}

#[cfg(test)]
pub(crate) fn insert_session(id: String, owner: String) {{
    lock_ordered(&*STATE, LockLevel::SdkState, "{slug}.state")
        .sessions
        .insert(id, owner);
}}
"""

    http_rs = f"""//! HTTP request router for the {display} local LAN stand-in.
//!
//! Store, billing, purchase, entitlement, license, and admin endpoints are
//! strictly refused with `403` (`LEGAL.md`).

use crate::https::{{HttpResponse, Request}};
use crate::util::json::Json;

/// Maximum accepted HTTP request body size (1 MiB).
const MAX_HTTP_BODY: usize = 1024 * 1024;

const REFUSED_PREFIXES: [&str; 6] = [
    "/store",
    "/billing",
    "/purchase",
    "/entitlement",
    "/license",
    "/admin",
];

fn error_json(code: u16, message: &str) -> String {{
    Json::obj(vec![
        ("code", Json::u64(u64::from(code))),
        ("error", Json::str(message)),
    ])
    .to_string()
}}

/// Whether `path` targets a refused store, billing, purchase, entitlement, license, or admin endpoint.
pub fn is_refused_path(path: &str) -> bool {{
    let lower = path.split('?').next().unwrap_or(path).to_ascii_lowercase();
    REFUSED_PREFIXES.iter().any(|p| {{
        lower == *p
            || lower.starts_with(&format!("{{p}}/"))
            || lower.contains(&format!("/{{}}", p.trim_start_matches('/')))
    }})
}}

/// Answers {display} HTTP/HTTPS requests on PeerParty's local HTTPS server.
pub fn handle(req: &Request) -> HttpResponse {{
    if req.body.len() > MAX_HTTP_BODY {{
        return HttpResponse::json(413, error_json(413, "request body too large"));
    }}
    if is_refused_path(&req.path) {{
        return HttpResponse::json(
            403,
            error_json(
                403,
                "store, billing, purchase, entitlement, license, and admin endpoints are disabled in local play",
            ),
        );
    }}

    let method = req.method.to_ascii_uppercase();
    let clean = req.path.split('?').next().unwrap_or(&req.path);

    if method == "GET" && (clean == "/" || clean == "/health") {{
        let body = Json::obj(vec![
            ("status", Json::str("ok")),
            ("service", Json::str("{slug}")),
        ])
        .to_string();
        return HttpResponse::json(200, body);
    }}

    crate::log!("{slug} {{method}} {{clean}} -> 404");
    HttpResponse::json(404, error_json(404, "endpoint not found"))
}}
"""

    tests_rs = f"""//! Unit tests for `peerparty_hook_{slug}`.

use crate::https::Request;
use super::{{config, handle, state}};

fn make_req(method: &str, path: &str, body: &str) -> Request {{
    Request {{
        method: method.to_string(),
        path: path.to_string(),
        headers: vec![("Host".to_string(), "{domain}".to_string())],
        body: body.as_bytes().to_vec(),
    }}
}}

#[test]
fn health_endpoint_returns_ok() {{
    let resp = handle(&make_req("GET", "/health", ""));
    assert_eq!(resp.status, 200);
    assert!(resp.body_str().contains("{slug}"));
}}

#[test]
fn refuses_commerce_and_admin_paths() {{
    for path in [
        "/store/purchases",
        "/billing/checkout",
        "/entitlements",
        "/licenses",
        "/admin/reset",
    ] {{
        let resp = handle(&make_req("GET", path, ""));
        assert_eq!(resp.status, 403, "expected 403 for {{path}}");
    }}
}}

#[test]
fn matches_builtin_and_custom_hosts() {{
    let custom = config::parse_config_hosts(r#"{{"hosts":["self.example.org:8080"]}}"#);
    assert!(config::is_host_with("api.{domain}:443", &custom));
    assert!(config::is_host_with("self.example.org", &custom));
    assert!(!config::is_host_with("www.example.com", &custom));
}}

#[test]
fn state_tracks_inserted_sessions() {{
    let before = state::session_count();
    state::insert_session("sess-1".to_string(), "player-1".to_string());
    assert!(state::session_count() > before);
}}
"""

    agents_md = f"""# `hook_{slug}` Subsystem Guide

Local LAN stand-in for {display} HTTPS/HTTP endpoints, extracted from `peerparty_hook`.

## Key Modules
- `crates/hooks/hook_{slug}/src/lib.rs`: crate root enforcing `#![forbid(unsafe_code)]`, prelude wiring, and conformance test macro.
- `crates/hooks/hook_{slug}/src/{slug}/mod.rs`: `SESSION_NS`, `cert_names()`, `wanted()`, and `redirect()`.
- `crates/hooks/hook_{slug}/src/{slug}/config.rs`: `HOST_RULES`, custom host loading, and SDK detection stub.
- `crates/hooks/hook_{slug}/src/{slug}/state.rs`: traced in-memory session state (`LockLevel::SdkState`).
- `crates/hooks/hook_{slug}/src/{slug}/http.rs`: HTTP request router with strict `403` commerce/admin refusal.

## Invariants
- `#![forbid(unsafe_code)]` — pure safe Rust.
- Store, billing, purchase, entitlement, license, and admin endpoints must strictly return `403` (`LEGAL.md`).
- Use `peerparty_base::sync::traced::Mutex` with `LockLevel::SdkState`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_{slug} -- -D warnings`
- `cargo nextest run --locked -p peerparty_hook_{slug}`
"""

    return {
        f"{crate_dir}/AGENTS.md": agents_md,
        f"{crate_dir}/Cargo.toml": cargo_toml,
        f"{crate_dir}/src/lib.rs": lib_rs,
        f"{crate_dir}/src/{slug}/mod.rs": mod_rs,
        f"{crate_dir}/src/{slug}/config.rs": config_rs,
        f"{crate_dir}/src/{slug}/state.rs": state_rs,
        f"{crate_dir}/src/{slug}/http.rs": http_rs,
        f"{crate_dir}/src/{slug}/tests.rs": tests_rs,
    }


def format_checklist(slug: str, display: str) -> str:
    upper = slug.upper()
    pascal = to_pascal_case(slug)
    return f"""
Wiring checklist for `peerparty_hook_{slug}` ({display}):
  1. Cargo.toml:
     - Add "crates/hooks/hook_{slug}" to `[workspace].members`.
  2. crates/core/protocol/src/env.rs:
     - Add `pub const MODE_{upper}: &str = "PEERPARTY_MODE_{upper}";`
     - Add `pub const {upper}_HOSTS: &str = "PEERPARTY_{upper}_HOSTS";` (if custom hosts supported).
  3. crates/core/protocol/src/catalog.rs:
     - Add `SdkEntry {{ layer: Some("{slug}"), uses_https: true, ..sdk("{slug}", "{display}", env::MODE_{upper}, AutoProbe::None) }}` to `SDKS`.
     - Add `service("{slug}", false)` to `LAYERS`.
  4. crates/hooks/hook/Cargo.toml & crates/hooks/hook/src/{slug}.rs:
     - Add `peerparty_hook_{slug} = {{ path = "../hook_{slug}" }}` dependency.
     - Add shim module exporting `HTTPS`, `DNS`, `SESSION_NS`, `handle`, `redirect`, `config`, `wanted`.
     - Register `mod {slug};` in `crates/hooks/hook/src/lib.rs`.
  5. crates/hooks/hook/src/hub/mod.rs:
     - Add `&crate::{slug}::DNS` to `DNS`.
     - Add `&crate::{slug}::HTTPS` to `HTTPS` (before `&crate::playfab::HTTPS` catch-all).
     - Add `crate::{slug}::SESSION_NS` to `OTHER_LOBBIES` (if publishing sessions/lobbies).
     - Add a sample host ownership assertion in `hosts_belong_to_one_dns_service`.
  6. crates/hooks/hook/src/watch/sdk.rs (only if native DLL exports exist):
     - Add `Sdk::{pascal}` variant, `label`, and `identify` export match.
  7. crates/app/scan/src/compat.rs & crates/core/protocol/src/detect.rs:
     - Add `DetectedSdk::{pascal}` filename/marker detection and unit test.
  8. docs/design/front-ends/*.md:
     - Add `### {display} (`crates/hooks/hook_{slug}/src/{slug}/`)` heading to the matching front-end family file (required by catalog-sync hygiene check).
  9. docs/env-vars.md:
     - Document `MODE_{upper}` (`PEERPARTY_MODE_{upper}`) (required by env-vars-doc hygiene check).
  10. AGENTS.md & docs/design.md:
     - Register `crates/hooks/hook_{slug}/AGENTS.md` under `## Layout` -> Tier 2b (required by agents-sync hygiene check).
     - Bump the Tier 2b crate count in `docs/design.md` (done automatically by `--wire`).
  11. docs/architecture-map.md:
     - Run `python3 tools/workspace_graph.py map --write` to update `docs/architecture-map.md`.
  12. Verify:
     - python3 tools/verify.py  # or `just verify`
     - python3 tools/hygiene_check.py
     - python3 -m unittest discover -s tools -p 'test_*.py' -v
     - cargo clippy --locked --no-deps --all-targets -p peerparty_hook_{slug} -- -D warnings
     - cargo nextest run --locked -p peerparty_hook_{slug}
"""


def format_remaining_checklist(
    slug: str,
    display: str,
    wired: list[str],
    *,
    in_sync: set[str] | None = None,
) -> str:
    pascal = to_pascal_case(slug)
    wired_set = set(wired)
    done_docs = wired_set | (in_sync or set())
    wired_note = (
        "\nMechanically wired:\n" + "".join(f"  - {rel}\n" for rel in wired)
        if wired
        else ""
    )
    items: list[str] = [
        (
            f"crates/hooks/hook/src/{slug}.rs:\n"
            f"     - Add shim module exporting `HTTPS`, `DNS`, `SESSION_NS`, `handle`, `redirect`, `config`, `wanted`."
        ),
        (
            "crates/hooks/hook/src/hub/mod.rs:\n"
            f"     - Add `&crate::{slug}::DNS` to `DNS`.\n"
            f"     - Add `&crate::{slug}::HTTPS` to `HTTPS` (before `&crate::playfab::HTTPS` catch-all).\n"
            f"     - Add `crate::{slug}::SESSION_NS` to `OTHER_LOBBIES` (if publishing sessions/lobbies).\n"
            "     - Add a sample host ownership assertion in `hosts_belong_to_one_dns_service`."
        ),
        (
            "crates/hooks/hook/src/watch/sdk.rs (only if native DLL exports exist):\n"
            f"     - Add `Sdk::{pascal}` variant, `label`, and `identify` export match."
        ),
        (
            "crates/app/scan/src/compat.rs & crates/core/protocol/src/detect.rs:\n"
            f"     - Add `DetectedSdk::{pascal}` filename/marker detection and unit test."
        ),
        (
            "docs/design/front-ends/*.md:\n"
            f"     - Add `### {display} (`crates/hooks/hook_{slug}/src/{slug}/`)` heading to the matching front-end family file (required by catalog-sync hygiene check)."
        ),
    ]
    if "docs/env-vars.md" not in done_docs:
        items.append(
            "docs/env-vars.md:\n"
            f"     - Document `MODE_{slug.upper()}` (`PEERPARTY_MODE_{slug.upper()}`)."
        )
    if "AGENTS.md" not in done_docs:
        items.append(
            "AGENTS.md:\n"
            f"     - Register `crates/hooks/hook_{slug}/AGENTS.md` under `## Layout` -> Tier 2b (required by agents-sync hygiene check)."
        )
    if "docs/design.md" not in done_docs:
        items.append(
            "docs/design.md:\n"
            "     - Bump the Tier 2b crate count (`N Tier 2b crates total`)."
        )
    if "docs/architecture-map.md" not in done_docs:
        items.append(
            "docs/architecture-map.md:\n"
            "     - Run `python3 tools/workspace_graph.py map --write` to update `docs/architecture-map.md`."
        )
    items.append(
        "Verify:\n"
        "     - python3 tools/verify.py  # or `just verify`\n"
        "     - python3 tools/hygiene_check.py\n"
        "     - python3 -m unittest discover -s tools -p 'test_*.py' -v\n"
        f"     - cargo clippy --locked --no-deps --all-targets -p peerparty_hook_{slug} -- -D warnings\n"
        f"     - cargo nextest run --locked -p peerparty_hook_{slug}"
    )
    numbered = "".join(f"  {idx}. {body}\n" for idx, body in enumerate(items, 1))
    return f"""{wired_note}
Remaining domain-specific steps for `peerparty_hook_{slug}` ({display}):
{numbered}"""


def _warn_missing_anchor(rel: str, description: str) -> None:
    print(f"WARN: --wire skipped {rel}: anchor not found ({description})", file=sys.stderr)


def _insert_sorted_hook_member(text: str, member: str) -> str | None:
    if f'"{member}"' in text:
        return None
    m = re.search(r'(members\s*=\s*\[)([^\]]*)(\])', text)
    if not m:
        _warn_missing_anchor("Cargo.toml", "members = [...]")
        return None
    items = re.findall(r'"([^"]+)"', m.group(2))
    hook_indices = [i for i, item in enumerate(items) if item.startswith("crates/hooks/hook_")]
    if hook_indices:
        # Insert in sorted position among crates/hooks/hook_* entries.
        insert_at = hook_indices[-1] + 1
        for i in hook_indices:
            if items[i] > member:
                insert_at = i
                break
        items.insert(insert_at, member)
    else:
        items.append(member)
    joined = ", ".join(f'"{item}"' for item in items)
    return text[:m.start()] + f"{m.group(1)}{joined}{m.group(3)}" + text[m.end():]


def _insert_hook_cargo_dep(text: str, slug: str) -> str | None:
    dep_line = f'peerparty_hook_{slug} = {{ path = "../hook_{slug}" }}'
    if f"peerparty_hook_{slug} =" in text:
        return None
    lines = text.splitlines(keepends=True)
    hook_indices = [
        i for i, line in enumerate(lines) if line.startswith("peerparty_hook_") and "=" in line
    ]
    if not hook_indices:
        _warn_missing_anchor("crates/hooks/hook/Cargo.toml", "peerparty_hook_* dependency entries")
        return None
    insert_at = hook_indices[-1] + 1
    for i in hook_indices:
        if lines[i] > dep_line:
            insert_at = i
            break
    lines.insert(insert_at, dep_line + "\n")
    return "".join(lines)


def _insert_hook_lib_mod(text: str, slug: str) -> str | None:
    mod_line = f"mod {slug};"
    if re.search(rf"(?m)^mod\s+{re.escape(slug)}\s*;", text):
        return None
    lines = text.splitlines(keepends=True)
    marker = next((i for i, line in enumerate(lines) if line.strip() == "// The SDK layers."), None)
    if marker is None:
        _warn_missing_anchor("crates/hooks/hook/src/lib.rs", "// The SDK layers.")
        return None
    sdk_indices: list[int] = []
    for i in range(marker + 1, len(lines)):
        s = lines[i].strip()
        if not s:
            break
        if s.startswith("mod ") and s.endswith(";"):
            sdk_indices.append(i)
    if not sdk_indices:
        lines.insert(marker + 1, mod_line + "\n")
        return "".join(lines)
    insert_at = sdk_indices[-1] + 1
    for i in sdk_indices:
        if lines[i].strip() > mod_line:
            insert_at = i
            break
    lines.insert(insert_at, mod_line + "\n")
    return "".join(lines)


def _insert_env_mode_const(text: str, slug: str, display: str) -> str | None:
    upper = slug.upper()
    const_name = f"MODE_{upper}"
    if re.search(rf"(?m)^pub\s+const\s+{re.escape(const_name)}\s*:", text):
        return None
    lines = text.splitlines(keepends=True)
    insert_at = None
    for i, line in enumerate(lines):
        if line.startswith("pub const MODE_") and "MODE_STEAMID" not in line and "MODE_PREFIX" not in line:
            insert_at = i + 1
    if insert_at is None:
        _warn_missing_anchor("crates/core/protocol/src/env.rs", "pub const MODE_* constants")
        return None
    entry = f'/// Mode override for {display}.\npub const {const_name}: &str = "PEERPARTY_{const_name}";\n'
    lines.insert(insert_at, entry)
    return "".join(lines)


def _insert_catalog_entries(text: str, slug: str, display: str) -> str | None:
    upper = slug.upper()
    changed = False
    new_text = text
    if f'layer: Some("{slug}")' not in new_text:
        anchor = "    // Whether the game gets a SteamID of its own"
        sdk_block = (
            f"    SdkEntry {{\n"
            f'        layer: Some("{slug}"),\n'
            f"        uses_https: true,\n"
            f'        ..sdk("{slug}", "{display}", env::MODE_{upper}, AutoProbe::None)\n'
            f"    }},\n"
        )
        if anchor in new_text:
            new_text = new_text.replace(anchor, sdk_block + anchor, 1)
            changed = True
        else:
            _warn_missing_anchor(
                "crates/core/protocol/src/catalog.rs",
                "// Whether the game gets a SteamID of its own",
            )
    if f'service("{slug}",' not in new_text:
        layer_anchor = '    // The game\'s own SteamID for this PC'
        layer_block = (
            f"    LayerEntry {{\n"
            f"        on_game_page: false,\n"
            f'        ..service("{slug}", true)\n'
            f"    }},\n"
        )
        if layer_anchor in new_text:
            new_text = new_text.replace(layer_anchor, layer_block + layer_anchor, 1)
            changed = True
        else:
            _warn_missing_anchor(
                "crates/core/protocol/src/catalog.rs",
                "// The game's own SteamID for this PC",
            )
    return new_text if changed else None


def _sync_agents_crate_count(text: str, crate_count: int) -> str:
    """Set workspace crate counts in root `AGENTS.md` to `crate_count`."""
    updated = re.sub(
        r"(The workspace has )(\d+)( crates\b)",
        lambda cm: f"{cm.group(1)}{crate_count}{cm.group(3)}",
        text,
        count=1,
    )
    return re.sub(
        r"(Scoped subsystem guides \()(\d+)( crates;)",
        lambda cm: f"{cm.group(1)}{crate_count}{cm.group(3)}",
        updated,
        count=1,
    )


def _insert_agents_guide(
    text: str,
    slug: str,
    *,
    crate_count: int | None = None,
) -> str | None:
    """Insert `crates/hooks/hook_<slug>/AGENTS.md` into root `AGENTS.md` Tier 2b list."""
    entry = f"crates/hooks/hook_{slug}/AGENTS.md"
    if f"`{entry}`" in text:
        if crate_count is None:
            return None
        updated = _sync_agents_crate_count(text, crate_count)
        return updated if updated != text else None
    m = re.search(r"(?ms)^(- Tier 2b: )(.+?)(?=^- Tier 3:|\Z)", text)
    if not m:
        _warn_missing_anchor("AGENTS.md", "- Tier 2b: ... - Tier 3:")
        return None
    guides = re.findall(r"`(crates/hooks/hook_[^/]+/AGENTS\.md)`", m.group(2))
    if not guides:
        _warn_missing_anchor("AGENTS.md", "hook_*/AGENTS.md entries under - Tier 2b:")
        return None
    guides_sorted = sorted({*guides, entry})
    # Wrap at ~85 chars with 2-space continuation indent matching existing AGENTS.md style.
    lines: list[str] = []
    cur = m.group(1)
    for idx, g in enumerate(guides_sorted):
        tok = f"`{g}`" + ("," if idx < len(guides_sorted) - 1 else "")
        if cur == m.group(1):
            cur += tok
        elif len(cur) + 1 + len(tok) <= 85:
            cur += " " + tok
        else:
            lines.append(cur)
            cur = "  " + tok
    lines.append(cur)
    new_block = "\n".join(lines) + "\n"
    updated = text[: m.start()] + new_block + text[m.end() :]
    # Set crate counts from Cargo.toml when available, falling back to +1 for standalone calls.
    if crate_count is not None:
        return _sync_agents_crate_count(updated, crate_count)
    updated = re.sub(
        r"(The workspace has )(\d+)( crates\b)",
        lambda cm: f"{cm.group(1)}{int(cm.group(2)) + 1}{cm.group(3)}",
        updated,
        count=1,
    )
    updated = re.sub(
        r"(Scoped subsystem guides \()(\d+)( crates;)",
        lambda cm: f"{cm.group(1)}{int(cm.group(2)) + 1}{cm.group(3)}",
        updated,
        count=1,
    )
    return updated


def _insert_env_vars_doc(text: str, slug: str, display: str) -> str | None:
    """Insert `MODE_<UPPER>` (`PEERPARTY_MODE_<UPPER>`) alphabetically among `MODE_*` rows."""
    upper = slug.upper()
    const_name = f"MODE_{upper}"
    var_name = f"PEERPARTY_{const_name}"
    if f"`{const_name}`" in text:
        return None
    row = f"| `{const_name}` | `{var_name}` | Mode override for {display}. |\n"
    lines = text.splitlines(keepends=True)
    mode_rows: list[tuple[int, str]] = []
    for i, line in enumerate(lines):
        m = re.match(r"^\|\s*`(MODE_[A-Z0-9_]+)`\s*\|", line)
        if not m:
            continue
        name = m.group(1)
        if name in ("MODE_PREFIX", "MODE_STEAMID"):
            continue
        mode_rows.append((i, name))
    if not mode_rows:
        _warn_missing_anchor("docs/env-vars.md", "| `MODE_*` | rows")
        return None
    # Insert at first row whose constant name sorts after `const_name`, else after the last one.
    insert_at = mode_rows[-1][0] + 1
    for idx, name in mode_rows:
        if name > const_name:
            insert_at = idx
            break
    lines.insert(insert_at, row)
    return "".join(lines)


def _update_architecture_map(root: pathlib.Path, *, dry_run: bool) -> bool:
    """Regenerate `docs/architecture-map.md` using `tools/workspace_graph` if valid."""
    tools_dir = str(pathlib.Path(__file__).resolve().parent)
    if tools_dir not in sys.path:
        sys.path.insert(0, tools_dir)
    import workspace_graph as wg

    map_path = root / wg.ARCHITECTURE_MAP_REL
    if not (root / "Cargo.toml").is_file():
        return False
    try:
        graph = wg.load_workspace(root)
        expected = wg.render_architecture_map(graph)
    except (AssertionError, FileNotFoundError, KeyError, ValueError):
        return False
    actual = map_path.read_text(encoding="utf-8").replace("\r\n", "\n") if map_path.is_file() else None
    if actual == expected:
        return False
    if not dry_run:
        map_path.parent.mkdir(parents=True, exist_ok=True)
        map_path.write_text(expected, encoding="utf-8", newline="\n")
    return True


def _count_workspace_crates(cargo_toml_text: str) -> int | None:
    """Count total workspace crates listed in `Cargo.toml`."""
    m = re.search(r"members\s*=\s*\[([^\]]*)\]", cargo_toml_text)
    if not m:
        return None
    return len(re.findall(r'"([^"]+)"', m.group(1)))


def _count_tier2b_crates(cargo_toml_text: str) -> int | None:
    """Count Tier 2b hook crates (`crates/hooks/hook_*`, excluding `hook_rt`) in `Cargo.toml`."""
    m = re.search(r"members\s*=\s*\[([^\]]*)\]", cargo_toml_text)
    if not m:
        return None
    items = re.findall(r'"([^"]+)"', m.group(1))
    return sum(
        1
        for item in items
        if item.startswith("crates/hooks/hook_") and item != "crates/hooks/hook_rt"
    )


def _sync_design_tier2b_count(text: str, actual_count: int) -> str | None:
    """Set `N Tier 2b crates total` in `docs/design.md` to `actual_count` if different."""
    m = re.search(r"(\()(\d+)( Tier 2b crates total\b)", text)
    if not m:
        _warn_missing_anchor("docs/design.md", "(N Tier 2b crates total)")
        return None
    if int(m.group(2)) == actual_count:
        return None
    return text[: m.start()] + f"{m.group(1)}{actual_count}{m.group(3)}" + text[m.end() :]


def wire_workspace(
    root: pathlib.Path,
    slug: str,
    display: str,
    *,
    dry_run: bool = False,
) -> list[str]:
    """Apply deterministic, idempotent mechanical wiring edits for `hook_<slug>`.

    Returns the list of repo-relative files updated (or that would be updated with `dry_run`).
    """
    valid_slug = validate_slug(slug)
    label = display.strip() or valid_slug
    member = f"crates/hooks/hook_{valid_slug}"
    cargo_path = root / "Cargo.toml"
    projected_cargo_text: str | None = None
    if cargo_path.is_file():
        projected_cargo_text = cargo_path.read_text(encoding="utf-8")
        projected = _insert_sorted_hook_member(projected_cargo_text, member)
        if projected is not None:
            projected_cargo_text = projected
    workspace_crate_count = (
        _count_workspace_crates(projected_cargo_text)
        if projected_cargo_text is not None
        else None
    )
    plan: list[tuple[str, object]] = [
        ("Cargo.toml", lambda t: _insert_sorted_hook_member(t, member)),
        ("crates/hooks/hook/Cargo.toml", lambda t: _insert_hook_cargo_dep(t, valid_slug)),
        ("crates/hooks/hook/src/lib.rs", lambda t: _insert_hook_lib_mod(t, valid_slug)),
        ("crates/core/protocol/src/env.rs", lambda t: _insert_env_mode_const(t, valid_slug, label)),
        ("crates/core/protocol/src/catalog.rs", lambda t: _insert_catalog_entries(t, valid_slug, label)),
        ("docs/env-vars.md", lambda t: _insert_env_vars_doc(t, valid_slug, label)),
        (
            "AGENTS.md",
            lambda t: _insert_agents_guide(t, valid_slug, crate_count=workspace_crate_count),
        ),
    ]
    wired: list[str] = []
    for rel, transform in plan:
        path = root / rel
        if not path.is_file():
            continue
        orig = path.read_text(encoding="utf-8")
        updated = transform(orig)  # type: ignore[operator]
        if updated is not None and updated != orig:
            if not dry_run:
                path.write_text(updated, encoding="utf-8", newline="\n")
            wired.append(rel)
    design_path = root / "docs" / "design.md"
    if projected_cargo_text is not None and design_path.is_file():
        actual_count = _count_tier2b_crates(projected_cargo_text)
        if actual_count is not None:
            orig = design_path.read_text(encoding="utf-8")
            updated = _sync_design_tier2b_count(orig, actual_count)
            if updated is not None and updated != orig:
                if not dry_run:
                    design_path.write_text(updated, encoding="utf-8", newline="\n")
                wired.append("docs/design.md")
    if _update_architecture_map(root, dry_run=dry_run):
        wired.append("docs/architecture-map.md")
    return wired


def scaffold(
    root: pathlib.Path,
    slug: str,
    display: str,
    *,
    dry_run: bool = False,
    force: bool = False,
) -> list[pathlib.Path]:
    """Generate the crate files under `root` (or preview them if `dry_run`)."""
    valid_slug = validate_slug(slug)
    files = render_files(valid_slug, display.strip() or valid_slug)
    targets = [root / rel for rel in files]

    if not force:
        existing = [p for p in targets if p.exists()]
        if existing:
            joined = ", ".join(p.relative_to(root).as_posix() for p in existing)
            raise FileExistsError(
                f"refusing to overwrite existing files (pass --force to override): {joined}"
            )

    if not dry_run:
        for rel, content in files.items():
            path = root / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8", newline="\n")

    return targets


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Scaffold a new #![forbid(unsafe_code)] BaaS hook crate in PeerParty."
    )
    parser.add_argument(
        "--name",
        required=True,
        help="Lowercase SDK slug without 'hook_' prefix (e.g. 'colyseus').",
    )
    parser.add_argument(
        "--display",
        required=True,
        help='Human-readable SDK display name (e.g. "Colyseus").',
    )
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=ROOT_DEFAULT,
        help="Repository root directory (defaults to parent of tools/).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print files that would be created and the wiring checklist without writing.",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Allow overwriting existing files in hook_<slug>/.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit JSON output with created_files and checklist.",
    )
    parser.add_argument(
        "--wire",
        action="store_true",
        help=(
            "Apply deterministic mechanical wiring edits (Cargo.toml, hook/Cargo.toml, "
            "hook/src/lib.rs, protocol/src/env.rs, protocol/src/catalog.rs, "
            "docs/env-vars.md, AGENTS.md, docs/design.md, and docs/architecture-map.md) "
            "and print only the remaining domain-specific steps."
        ),
    )
    return parser


def _docs_already_in_sync(root: pathlib.Path, slug: str, *, dry_run: bool) -> set[str]:
    """Return doc paths managed by `--wire` that already match the workspace state."""
    in_sync: set[str] = set()
    env_doc_path = root / "docs" / "env-vars.md"
    if (
        env_doc_path.is_file()
        and f"`MODE_{slug.upper()}`" in env_doc_path.read_text(encoding="utf-8")
    ):
        in_sync.add("docs/env-vars.md")
    cargo_path = root / "Cargo.toml"
    cargo_text = cargo_path.read_text(encoding="utf-8") if cargo_path.is_file() else None
    if cargo_text is not None and dry_run:
        projected = _insert_sorted_hook_member(cargo_text, f"crates/hooks/hook_{slug}")
        if projected is not None:
            cargo_text = projected
    agents_path = root / "AGENTS.md"
    if agents_path.is_file():
        agents_text = agents_path.read_text(encoding="utf-8")
        if f"`crates/hooks/hook_{slug}/AGENTS.md`" in agents_text:
            agents_synced = True
            ws_count = _count_workspace_crates(cargo_text) if cargo_text is not None else None
            if ws_count is not None:
                m_ws = re.search(r"The workspace has (\d+) crates\b", agents_text)
                m_sc = re.search(r"Scoped subsystem guides \((\d+) crates;", agents_text)
                if (m_ws and int(m_ws.group(1)) != ws_count) or (
                    m_sc and int(m_sc.group(1)) != ws_count
                ):
                    agents_synced = False
            if agents_synced:
                in_sync.add("AGENTS.md")
    design_path = root / "docs" / "design.md"
    if cargo_text is not None and design_path.is_file():
        actual_count = _count_tier2b_crates(cargo_text)
        if actual_count is not None:
            design_text = design_path.read_text(encoding="utf-8")
            m = re.search(r"\((\d+) Tier 2b crates total\b", design_text)
            if m and int(m.group(1)) == actual_count:
                in_sync.add("docs/design.md")
    if not dry_run:
        tools_dir = str(pathlib.Path(__file__).resolve().parent)
        if tools_dir not in sys.path:
            sys.path.insert(0, tools_dir)
        import workspace_graph as wg

        map_path = root / wg.ARCHITECTURE_MAP_REL
        if cargo_path.is_file() and map_path.is_file():
            try:
                expected = wg.render_architecture_map(wg.load_workspace(root))
            except (AssertionError, FileNotFoundError, KeyError, ValueError):
                expected = None
            if expected is not None:
                actual = map_path.read_text(encoding="utf-8").replace("\r\n", "\n")
                if actual == expected:
                    in_sync.add("docs/architecture-map.md")
    return in_sync


def main(argv: list[str] | None = None) -> int:
    import json

    args = build_parser().parse_args(argv)
    try:
        slug = validate_slug(args.name)
        root = args.root.resolve()
        targets = scaffold(
            root,
            slug,
            args.display,
            dry_run=args.dry_run,
            force=args.force,
        )
        wired = (
            wire_workspace(root, slug, args.display, dry_run=args.dry_run)
            if args.wire
            else []
        )
    except (ValueError, FileExistsError) as exc:
        if args.as_json:
            print(json.dumps({"error": str(exc)}), file=sys.stderr)
        else:
            print(f"error: {exc}", file=sys.stderr)
        return 2

    display = args.display.strip() or slug
    in_sync = (
        _docs_already_in_sync(root, slug, dry_run=args.dry_run)
        if args.wire
        else None
    )
    checklist = (
        format_remaining_checklist(slug, display, wired, in_sync=in_sync)
        if args.wire
        else format_checklist(slug, display)
    )
    if args.as_json:
        payload: dict[str, object] = {
            "created_files": [path.relative_to(root).as_posix() for path in targets],
            "checklist": checklist.strip(),
        }
        if args.wire:
            payload["wired_files"] = wired
        print(json.dumps(payload, indent=2))
        return 0

    verb = "Would create" if args.dry_run else "Created"
    for path in targets:
        print(f"{verb}: {path.relative_to(root).as_posix()}")
    if args.wire:
        wire_verb = "Would wire" if args.dry_run else "Wired"
        for rel in wired:
            print(f"{wire_verb}: {rel}")
    print(checklist)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
