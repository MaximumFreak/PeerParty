//! Builds the hook DLL for x64 and x86 and hands them, uncompressed, to `include_bytes!`,
//! so `peerparty.exe` is the only file anyone needs. The nested builds get their own
//! target directory inside the outer one: cargo locks per target directory, and a
//! shared one would deadlock.
//!
//! Also gives the exe its resources: the icon (drawn from `protocol/src/icon_art.rs`,
//! the window's too), a manifest (run as the user, never elevated; the Windows versions it
//! knows), and a version resource naming it PeerParty. The version is the package version
//! plus a build number, the commits since git's `v<version>` tag (`git describe`): 0.1.0.5
//! is five commits after v0.1.0. Two builds can share that number (another branch, or
//! changes not committed yet), so the version strings also carry the commit and say
//! when the working tree had changes (`v0.1.0-5-gabc1234-dirty`).

#![expect(
    clippy::expect_used,
    reason = "build script aborts compilation on missing Cargo env vars or I/O failures"
)]

use std::env;
use std::path::PathBuf;

mod build_support;

/// Where the exe's DLLs come from (see `only_system_dlls` in main.rs for why). The
/// ones it names are looked for in System32 only (0x800, LOAD_LIBRARY_SEARCH_SYSTEM32).
/// That flag doesn't reach the DLLs those load in turn, so the ones Windows doesn't
/// always take from System32 (all but its "known DLLs") are loaded on first use,
/// by which time `main` has said where DLLs may come from. A new one that a
/// dependency starts to name belongs in this list: tools/dll-search-check.ps1 says so.
const MSVC_DELAY_LOAD_DLLS: &[&str] = &[
    "dwmapi",
    "uxtheme",
    "opengl32",
    "hid",
    "iphlpapi",
    "bcrypt",
    "bcryptprimitives",
    "advapi32",
    "crypt32",
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .ancestors()
        .nth(3)
        .expect("CARGO_MANIFEST_DIR workspace root")
        .to_path_buf();
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    println!("cargo:rerun-if-env-changed=PEERPARTY_HOOKS");
    println!("cargo:rerun-if-env-changed=PEERPARTY_HOOK_DIR");
    let windows = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let hook_dir_set = env::var_os("PEERPARTY_HOOK_DIR").is_some_and(|d| !d.is_empty());
    let hooks_disabled = env::var("PEERPARTY_HOOKS").ok().as_deref() == Some("none");
    if windows && !hooks_disabled && !hook_dir_set {
        build_support::workspace::emit_hook_rerun_directives(&root);
    }
    build_support::hooks::prepare_hooks(&root, &out);
    build_support::version::emit_build_sha(&root);
    build_support::icon::emit_icon_rerun_directives(&root);
    build_support::icon::emit_icon_png(&root);
    build_support::version::emit_version_resource(&root, &out);
    build_support::icon::emit_linux_icon(&root, &out);
    emit_msvc_linker_flags();
}

fn emit_msvc_linker_flags() {
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    // advapi32 is a known DLL itself, but its random number function is another
    // DLL's under its name, and that one is fetched when the name is looked up.
    for dll in MSVC_DELAY_LOAD_DLLS {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}.dll");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    // The flags reach the launcher's unit-test exe too, which imports none of some of
    // them: "/DELAYLOAD ignored" (LNK4199) says only that, and rustc shows linker
    // output as warnings since 1.100.
    println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
}
