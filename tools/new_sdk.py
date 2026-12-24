#!/usr/bin/env python3
"""Golden BaaS SDK hook crate scaffolder for PeerParty.

Generates a `#![forbid(unsafe_code)]` workspace crate (`hook_<slug>/`) following
the modern extracted BaaS hook layout (`hook_colyseus`, `hook_accelbyte`) with
the shared `peerparty_hook_rt::conformance` HTTP test harness, and prints the
exact wiring checklist for the rest of the workspace.

Usage:
    python3 tools/new_sdk.py --name example --display "Example SDK" --dry-run
    python3 tools/new_sdk.py --name example --display "Example SDK"
"""

from __future__ import annotations

import argparse
import pathlib
import re
import sys

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent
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
peerparty_core = {{ path = "../../core/core" }}
peerparty_hook_rt = {{ path = "../hook_rt" }}
peerparty_protocol = {{ path = "../../core/protocol" }}

[dev-dependencies]
peerparty_hook_rt = {{ path = "../hook_rt", features = ["test-util"] }}

[lints]
workspace = true
"""

    lib_rs = f"""//! {display} local LAN stand-in.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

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
  8. docs/design.md:
     - Add `### {display} (`hook_{slug}/`)` heading under `## Front ends` (required by catalog-sync hygiene check).
  9. AGENTS.md:
     - Register `hook_{slug}` under `## Layout` -> Tier 2b (required by agents-sync hygiene check).
  10. docs/architecture-map.md:
     - Run `python3 tools/workspace_graph.py map --write` to update `docs/architecture-map.md`.
  11. Verify:
     - python3 tools/hygiene_check.py
     - python3 -m unittest discover -s tools -p 'test_*.py' -v
     - cargo clippy --locked --no-deps --all-targets -p peerparty_hook_{slug} -- -D warnings
     - cargo nextest run --locked -p peerparty_hook_{slug}
"""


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
            joined = ", ".join(str(p.relative_to(root)) for p in existing)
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
    return parser


def main(argv: list[str] | None = None) -> int:
    import json

    args = build_parser().parse_args(argv)
    try:
        slug = validate_slug(args.name)
        targets = scaffold(
            args.root.resolve(),
            slug,
            args.display,
            dry_run=args.dry_run,
            force=args.force,
        )
    except (ValueError, FileExistsError) as exc:
        if args.as_json:
            print(json.dumps({"error": str(exc)}), file=sys.stderr)
        else:
            print(f"error: {exc}", file=sys.stderr)
        return 2

    root = args.root.resolve()
    checklist = format_checklist(slug, args.display.strip() or slug)
    if args.as_json:
        print(
            json.dumps(
                {
                    "created_files": [path.relative_to(root).as_posix() for path in targets],
                    "checklist": checklist.strip(),
                },
                indent=2,
            )
        )
        return 0

    verb = "Would create" if args.dry_run else "Created"
    for path in targets:
        print(f"{verb}: {path.relative_to(root)}")
    print(checklist)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
