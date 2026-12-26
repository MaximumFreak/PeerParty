use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{no_window, normalized};

const HOOKS: [(&str, &str); 2] = [
    ("x86_64-pc-windows-msvc", "PEERPARTY_HOOK64"),
    ("i686-pc-windows-msvc", "PEERPARTY_HOOK32"),
];

/// `PEERPARTY_HOOKS=x64` skips the 32-bit hook (the test suite, unless a test DLL is
/// 32-bit). The exe still compiles: that half is a stub, and a 32-bit game won't run
/// with it. Unset builds both, which is what a shipping exe needs.
///
/// `PEERPARTY_HOOKS=none` builds neither: both are stubs (a launcher that starts no game,
/// or a check). `PEERPARTY_HOOK_DIR` names a folder of hooks built elsewhere
/// (`peerparty_hook64.dll`, and `peerparty_hook32.dll` if there is one), embedded as they
/// are: how a build for Linux, which can't compile the Windows DLLs, gets them. A build
/// for another OS without it embeds stubs.
const HOOK_FILES: [&str; 2] = ["peerparty_hook64.dll", "peerparty_hook32.dll"];

/// Prepares embedded x64 and x86 hook DLL blobs according to target OS and
/// `PEERPARTY_HOOKS` / `PEERPARTY_HOOK_DIR`.
pub fn prepare_hooks(root: &Path, out: &Path) {
    println!("cargo:rerun-if-env-changed=PEERPARTY_HOOK_RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=PEERPARTY_HOOKS");
    println!("cargo:rerun-if-env-changed=PEERPARTY_HOOK_DIR");

    let windows = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let hook_dir = env::var_os("PEERPARTY_HOOK_DIR")
        .map(PathBuf::from)
        .filter(|d| !d.as_os_str().is_empty());

    if env::var("PEERPARTY_HOOKS").ok().as_deref() == Some("none") {
        for (_, key) in HOOKS {
            stub(out, key);
        }
    } else if let Some(dir) = hook_dir {
        // The folder too, so a hook added to it later is seen (a missing path would
        // rerun every build).
        println!("cargo:rerun-if-changed={}", dir.display());
        for ((_, key), file) in HOOKS.into_iter().zip(HOOK_FILES) {
            let dll = dir.join(file);
            if dll.is_file() {
                println!("cargo:rerun-if-changed={}", dll.display());
                embed(out, key, &dll);
            } else if key == "PEERPARTY_HOOK32" {
                println!(
                    "cargo:warning=no {} in PEERPARTY_HOOK_DIR: 32-bit games won't run with this build",
                    dll.display()
                );
                stub(out, key);
            } else {
                panic!("PEERPARTY_HOOK_DIR has no {}", dll.display());
            }
        }
    } else if !windows {
        println!(
            "cargo:warning=no hook DLLs for this target (set PEERPARTY_HOOK_DIR to embed ones built for Windows): games won't get the hook"
        );
        for (_, key) in HOOKS {
            stub(out, key);
        }
    } else {
        build_hooks(root, out);
    }
}

/// An empty hook for one that isn't embedded.
fn stub(out: &Path, key: &str) {
    let stub = out.join(format!("{}-stub.dll", key.to_ascii_lowercase()));
    super::write_if_changed(&stub, &[]).expect("writing a hook stub");
    embed(out, key, &stub);
}

/// Hands `include_bytes!` the hook DLL at `dll` uncompressed with a 24-byte header:
/// an 8-byte tag ("PPHK64" or "PPHK32" and two NULs, which the release check looks for),
/// the DLL's length and its FNV-1a hash (the name of the folder it's written out to, so
/// the launcher never hashes it at startup), then the raw DLL bytes. Keeping the DLLs
/// uncompressed avoids high-entropy blobs in `.rdata` that trigger AV heuristics.
fn embed(out: &Path, key: &str, dll: &Path) {
    let blob = out.join(format!("{}.bin", key.to_ascii_lowercase()));
    let seen = out.join(format!("{}.bin.src", key.to_ascii_lowercase()));
    let meta = std::fs::metadata(dll).unwrap_or_else(|e| panic!("{}: {e}", dll.display()));
    let stamp = format!(
        "{} {:?} {}",
        meta.len(),
        meta.modified().ok(),
        dll.display()
    );
    if !(blob.is_file() && std::fs::read_to_string(&seen).is_ok_and(|s| s == stamp)) {
        let bytes = std::fs::read(dll).unwrap_or_else(|e| panic!("{}: {e}", dll.display()));
        let tag: &[u8; 8] = if key.ends_with("32") {
            b"PPHK32\0\0"
        } else {
            b"PPHK64\0\0"
        };
        let mut out_bytes = Vec::with_capacity(24 + bytes.len());
        out_bytes.extend_from_slice(tag);
        out_bytes.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out_bytes.extend_from_slice(&fnv1a(&bytes).to_le_bytes());
        out_bytes.extend_from_slice(&bytes);
        std::fs::write(&blob, out_bytes).expect("writing an embedded hook");
        std::fs::write(&seen, stamp).expect("writing an embedded hook's stamp");
    }
    println!("cargo:rustc-env={key}={}", blob.display());
}

/// The same hash as `hooks::fnv1a` in the launcher.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Builds the hook DLLs with a nested cargo, for the exe to embed.
fn build_hooks(root: &Path, out: &Path) {
    // The outer target directory, from OUT_DIR's layout (CACHEDIR.TAG can't say: cargo
    // marks only some of its folders with it). Without the config's `..` hops: cl.exe
    // and link.exe, which the hook's build runs, can't open a file whose path as written
    // passes MAX_PATH, and those hops did once the nested build sat deeper.
    let nested = target_dir_of(out)
        .map(|t| normalized(&t).join("hook"))
        .unwrap_or_else(|| normalized(out).join("hook"));
    let profile = env::var("PROFILE").expect("PROFILE env var");
    let cargo = env::var("CARGO").expect("CARGO env var");
    // PROFILE is `debug` for dev and test, and `release` for every profile that
    // inherits release, testexe included. The directory under target/ is the real
    // name (debug, release, testexe), and that is the hook build we want.
    let profile_dir = profile_dir_of(out).unwrap_or(profile);
    let x64_only = env::var("PEERPARTY_HOOKS").ok().as_deref() == Some("x64");

    let built: Vec<(&str, &str)> = HOOKS
        .into_iter()
        .filter(|(triple, _)| !(x64_only && triple.starts_with("i686")))
        .collect();
    // Both architectures in one cargo run, so they compile side by side (one after the
    // other, each hook's single-unit link-time optimization kept most cores idle).
    let mut cmd = Command::new(&cargo);
    no_window(&mut cmd);
    cmd.current_dir(root)
        .args(["build", "-p", "peerparty_hook"]);
    for (triple, _) in &built {
        cmd.args(["--target", triple]);
    }
    cmd.arg("--target-dir")
        .arg(&nested)
        // Outer flags are for the launcher's target; the hook gets its own from
        // .cargo/config.toml.
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_TARGET_DIR");
    // A release build's flags for the hook too (the static CRT, and the path remapping
    // that keeps local paths out of the DLLs), when it passes them here. Preserve
    // frame pointers so 32-bit RtlCaptureStackBackTrace walks out of release hook frames.
    if let Ok(mut flags) = env::var("PEERPARTY_HOOK_RUSTFLAGS") {
        if !flags.contains("force-frame-pointers") {
            if !flags.is_empty() {
                flags.push('\x1f');
            }
            flags.push_str("-C\x1fforce-frame-pointers=yes");
        }
        cmd.env("CARGO_ENCODED_RUSTFLAGS", flags);
    }
    if profile_dir != "debug" {
        cmd.args(["--profile", &profile_dir]);
    }
    let status = cmd.status().expect("running cargo for the hook DLL");
    assert!(
        status.success(),
        "building peerparty_hook failed (rustup target add {}?)",
        built
            .iter()
            .map(|(t, _)| *t)
            .collect::<Vec<_>>()
            .join(" / ")
    );
    for (triple, key) in HOOKS {
        if x64_only && triple.starts_with("i686") {
            stub(out, key);
            continue;
        }
        let dll = nested
            .join(triple)
            .join(&profile_dir)
            .join("peerparty_hook.dll");
        assert!(dll.is_file(), "{} missing", dll.display());
        embed(out, key, &dll);
    }
}

/// The `build` folder `OUT_DIR` lives inside:
/// - `<profile>/build/<pkg>-<hash>/out` (Cargo through 1.99), or
/// - `<profile>/build/<pkg>/<hash>/out` (Cargo 1.100+ `build-dir` layout).
///
/// Only the 2nd and 3rd ancestors of `OUT_DIR` are inspected so a parent workspace
/// folder literally named `build` cannot be misidentified.
fn build_dir_of(out: &Path) -> Option<&Path> {
    out.ancestors()
        .skip(2)
        .take(2)
        .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("build"))
}

/// The target directory, from `target/<profile>/build/...` or
/// `target/<triple>/<profile>/build/...` (`build_dir_of`).
///
/// Falls back to `CARGO_TARGET_DIR` if a future Cargo `OUT_DIR` layout moves `build/`
/// outside the expected ancestor depth.
fn target_dir_of(out: &Path) -> Option<PathBuf> {
    if let Some(up) = build_dir_of(out)
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        let triple = env::var("TARGET").ok();
        return match up.file_name() {
            Some(n) if triple.as_deref() == n.to_str() => up.parent().map(Path::to_path_buf),
            _ => Some(up.to_path_buf()),
        };
    }
    env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .filter(|d| !d.as_os_str().is_empty())
}

/// The profile's output directory (`debug`, `release`, `testexe`): the folder that holds
/// `build` (`build_dir_of`).
fn profile_dir_of(out: &Path) -> Option<String> {
    build_dir_of(out)?
        .parent()?
        .file_name()?
        .to_str()
        .map(str::to_string)
}
