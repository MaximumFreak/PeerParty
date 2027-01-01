"""Template rendering and wiring checklists for `tools/new_sdk.py`."""

from __future__ import annotations


def to_pascal_case(slug: str) -> str:
    return "".join(part.capitalize() for part in slug.split("_") if part)


def render_files(slug: str, display: str) -> dict[str, str]:
    """Return mapping of repo-relative file path -> generated content."""
    crate_dir = f"crates/hooks/hook_{slug}"
    pascal = to_pascal_case(slug)
    upper = slug.upper()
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
#![deny(missing_docs)]
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable))]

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
        // Wire `peerparty_protocol::env::{upper}_HOSTS` here once added to `protocol/src/env.rs`.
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

#[cfg(test)]
pub(crate) fn reset_for_test() {{
    lock_ordered(&*STATE, LockLevel::SdkState, "{slug}.state")
        .sessions
        .clear();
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
        let name = p.trim_start_matches('/');
        let plural = format!("{{name}}s");
        lower.split('/').any(|seg| seg == name || seg == plural)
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

use std::sync::{{Mutex, MutexGuard, PoisonError}};

use crate::https::Request;
use super::{{config, handle, state}};

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock_state() -> MutexGuard<'static, ()> {{
    let guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    state::reset_for_test();
    guard
}}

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
    let _guard = lock_state();
    assert_eq!(state::session_count(), 0);
    state::insert_session("sess-1".to_string(), "player-1".to_string());
    assert_eq!(state::session_count(), 1);
}}
"""

    agents_md = f"""# `hook_{slug}` Subsystem Guide

Local LAN stand-in for {display} HTTPS/HTTP endpoints, extracted from `peerparty_hook`.

## Key Modules
- `crates/hooks/hook_{slug}/src/lib.rs`: crate root enforcing `#![forbid(unsafe_code)]`, `#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable))]`, prelude wiring, and conformance test macro.
- `crates/hooks/hook_{slug}/src/{slug}/mod.rs`: `SESSION_NS`, `cert_names()`, `wanted()`, and `redirect()`.
- `crates/hooks/hook_{slug}/src/{slug}/config.rs`: `HOST_RULES`, custom host loading, and SDK detection stub.
- `crates/hooks/hook_{slug}/src/{slug}/state.rs`: traced in-memory session state (`LockLevel::SdkState`).
- `crates/hooks/hook_{slug}/src/{slug}/http.rs`: HTTP request router with strict `403` commerce/admin refusal.

## Invariants
- `#![forbid(unsafe_code)]` — pure safe Rust.
- `#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable))]` — no panicking indexing/panic/unreachable in non-test code.
- Store, billing, purchase, entitlement, license, and admin endpoints must strictly return `403` (`LEGAL.md`).
- Use `peerparty_base::sync::traced::Mutex` with `LockLevel::SdkState`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_{slug} -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_{slug}`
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
  9. tools/workspace_graph/graph.py:
     - Add "hook_{slug}" to `LINUX_HOOK_TEST_MEMBERS` if the crate stays `#![forbid(unsafe_code)]` / Linux-testable (done automatically by `--wire`).
  10. docs/env-vars.md:
     - Document `MODE_{upper}` (`PEERPARTY_MODE_{upper}`) (required by env-vars-doc hygiene check).
  11. AGENTS.md & docs/design.md:
     - Bump the workspace crate count in `AGENTS.md` (`The workspace has N crates` and `Scoped subsystem guides (N crates)`; done automatically by `--wire`). `docs/architecture-map.md` owns the per-crate guide index.
     - Bump the Tier 2c crate count in `docs/design.md` (done automatically by `--wire`).
  12. docs/architecture-map.md:
     - Run `python3 tools/workspace_graph.py map --write` to update `docs/architecture-map.md`.
  13. Verify:
     - python3 tools/verify.py  # or `just verify`
     - python3 tools/hygiene_check.py
     - python3 -m unittest discover -s tools -p 'test_*.py' -v
     - cargo clippy --locked --no-deps --all-targets -p peerparty_hook_{slug} -- -D warnings -D dead_code -D unused_imports
     - cargo nextest run --profile ci --locked -p peerparty_hook_{slug}
"""


def format_remaining_checklist(
    slug: str,
    display: str,
    wired: list[str],
    *,
    in_sync: set[str] | None = None,
    no_linux_test: bool = False,
) -> str:
    pascal = to_pascal_case(slug)
    wired_set = set(wired)
    done_docs = wired_set | (in_sync or set())
    wired_note = (
        "\nMechanically wired:\n" + "".join(f"  - {rel}\n" for rel in wired) if wired else ""
    )
    shim_item = (
        f"crates/hooks/hook/src/{slug}.rs:\n"
        f"     - Add shim module exporting `HTTPS`, `DNS`, `SESSION_NS`, `handle`, `redirect`, `config`, `wanted`."
    )
    if "crates/hooks/hook/src/lib.rs" not in done_docs:
        shim_item += (
            f"\n     - Register `mod {slug};` in `crates/hooks/hook/src/lib.rs` "
            "(deferred by `--wire` until the shim exists)."
        )
    items: list[str] = [
        shim_item,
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
    if no_linux_test:
        items.append(
            "tools/workspace_graph/graph.py:\n"
            f'     - Skipped adding "hook_{slug}" to `LINUX_HOOK_TEST_MEMBERS` (`--no-linux-test`).'
        )
    elif "tools/workspace_graph/graph.py" not in done_docs:
        items.append(
            "tools/workspace_graph/graph.py:\n"
            f'     - Add "hook_{slug}" to `LINUX_HOOK_TEST_MEMBERS` if the crate stays `#![forbid(unsafe_code)]` / Linux-testable.'
        )
    if "docs/env-vars.md" not in done_docs:
        items.append(
            "docs/env-vars.md:\n"
            f"     - Document `MODE_{slug.upper()}` (`PEERPARTY_MODE_{slug.upper()}`)."
        )
    if "AGENTS.md" not in done_docs:
        items.append(
            "AGENTS.md:\n"
            "     - Bump the workspace crate count (`The workspace has N crates` and `Scoped subsystem guides (N crates)`)."
        )
    if "docs/design.md" not in done_docs:
        items.append(
            "docs/design.md:\n     - Bump the Tier 2c crate count (`N Tier 2c crates total`)."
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
        f"     - cargo clippy --locked --no-deps --all-targets -p peerparty_hook_{slug} -- -D warnings -D dead_code -D unused_imports\n"
        f"     - cargo nextest run --profile ci --locked -p peerparty_hook_{slug}"
    )
    numbered = "".join(f"  {idx}. {body}\n" for idx, body in enumerate(items, 1))
    linux_note = ""
    if "tools/workspace_graph/graph.py" in wired_set:
        linux_note = (
            f'Note: `"hook_{slug}"` was added to `LINUX_HOOK_TEST_MEMBERS` in '
            "`tools/workspace_graph/graph.py`; remove it if you add Windows-only or "
            "unsafe dependencies.\n"
        )
    note = (
        f"\nNote: `hygiene_check.py` (`catalog-sync`) and `cargo-machete` will fail until "
        f"the remaining manual steps (`crates/hooks/hook/src/{slug}.rs`, "
        "`crates/hooks/hook/src/hub/mod.rs`, `docs/design/front-ends/*.md`) are completed.\n"
        + linux_note
    )
    return f"""{wired_note}{note}
Remaining domain-specific steps for `peerparty_hook_{slug}` ({display}):
{numbered}"""
