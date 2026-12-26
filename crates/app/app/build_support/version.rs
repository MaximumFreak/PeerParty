use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{icon, no_window, normalized};

/// Embeds the current commit SHA (`PEERPARTY_BUILD_SHA`) on every target so the
/// Nightly update channel can tell whether this binary already matches `nightly`.
/// When `PEERPARTY_NO_BUILD_SHA=1` (CI test/clippy/check runs), emit an empty SHA
/// without watching `GITHUB_SHA` so changing commits does not invalidate the launcher crate.
pub fn emit_build_sha(root: &Path) {
    println!("cargo:rerun-if-env-changed=PEERPARTY_NO_BUILD_SHA");
    println!("cargo:rerun-if-env-changed=PEERPARTY_BUILD_CHANNEL");
    let channel = env::var("PEERPARTY_BUILD_CHANNEL")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    println!("cargo:rustc-env=PEERPARTY_BUILD_CHANNEL={channel}");
    if env::var("PEERPARTY_NO_BUILD_SHA").ok().as_deref() == Some("1") {
        println!("cargo:rustc-env=PEERPARTY_BUILD_SHA=");
        return;
    }
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    let from_env = env::var("GITHUB_SHA")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    let sha = from_env.unwrap_or_else(|| {
        let mut git = Command::new("git");
        no_window(&mut git);
        git.current_dir(root)
            .args(["--no-optional-locks", "rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|s| s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or_default()
    });
    println!("cargo:rustc-env=PEERPARTY_BUILD_SHA={sha}");
}

/// The exe's icon, manifest and VERSIONINFO (the package version plus the build
/// number, and PeerParty's name), in one resource script.
pub fn emit_version_resource(root: &Path, out: &Path) {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let n = |k: &str| env::var(k).unwrap_or_else(|e| panic!("missing {k}: {e}"));
    let (build, describe) = build_number(root, &n("CARGO_PKG_VERSION"));
    let (major, minor, patch) = (
        n("CARGO_PKG_VERSION_MAJOR"),
        n("CARGO_PKG_VERSION_MINOR"),
        n("CARGO_PKG_VERSION_PATCH"),
    );
    let nums = format!("{major},{minor},{patch},{build}");
    // The strings name the commit too (the numbers can't).
    let v = if describe.is_empty() {
        format!("{major}.{minor}.{patch}.{build}")
    } else {
        format!("{major}.{minor}.{patch}.{build} ({describe})")
    };
    let ico = out.join("peerparty.ico");
    if !icon::is_up_to_date(root, &ico) {
        std::fs::write(&ico, icon::ico_file(&[16, 20, 24, 32, 40, 48, 64, 256]))
            .expect("writing peerparty.ico");
    }
    let manifest = out.join("peerparty.manifest");
    super::write_if_changed(&manifest, MANIFEST.as_bytes()).expect("writing peerparty.manifest");
    // rc.exe strings: backslashes doubled.
    let rc_path = |p: &Path| p.display().to_string().replace('\\', "\\\\");
    let (ico_rc, manifest_rc) = (rc_path(&ico), rc_path(&manifest));
    let rc = format!(
        r#"1 ICON "{ico_rc}"
1 24 "{manifest_rc}"
1 VERSIONINFO
FILEVERSION {nums}
PRODUCTVERSION {nums}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "PeerParty"
      VALUE "FileDescription", "PeerParty"
      VALUE "FileVersion", "{v}"
      VALUE "InternalName", "peerparty"
      VALUE "LegalCopyright", "MIT License"
      VALUE "OriginalFilename", "peerparty.exe"
      VALUE "ProductName", "PeerParty"
      VALUE "ProductVersion", "{v}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let path = out.join("version.rc");
    super::write_if_changed(&path, rc.as_bytes()).expect("writing version.rc");
    compile_resource(out, &path, &[&ico, &manifest, &path]);
}

/// Commits since the package version's `v<version>` tag (0 without git or the tag),
/// and git's whole description of the build ("" without).
fn build_number(root: &Path, version: &str) -> (u32, String) {
    if env::var("PEERPARTY_NO_BUILD_SHA").ok().as_deref() == Some("1") {
        return (0, String::new());
    }
    // Rerun when HEAD moves or a tag appears (a missing path would rerun every build).
    // Not for every change to the working tree, though `--dirty` would see it: watching
    // the launcher's sources ran this script, and the nested hook build, on every edit
    // to them. A build's "-dirty" is brought up to date by the next commit or hook change.
    // Nor git's index: `git status`, a commit and the `git describe` below rewrite it
    // whenever file times have moved, so the build after nearly any git command ran this
    // script again and relinked the exe (a minute) with nothing changed.
    if let Some((git_dir, common_dir)) = resolve_git_dirs(root) {
        let mut watch = vec![
            git_dir.join("HEAD"),
            common_dir.join("refs/tags"),
            common_dir.join("packed-refs"),
        ];
        if let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD"))
            && let Some(r) = head.trim().strip_prefix("ref: ")
        {
            watch.push(common_dir.join(r));
        }
        for p in watch.iter().filter(|p| p.exists()) {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    let tag = format!("v{version}");
    let mut git = Command::new("git");
    no_window(&mut git);
    let out = git
        .current_dir(root)
        // Reads only: the index's refreshed file times aren't written back.
        .args([
            "--no-optional-locks",
            "describe",
            "--tags",
            "--long",
            "--dirty",
            "--match",
            &tag,
        ])
        .output()
        .ok()
        .filter(|o| o.status.success());
    let Some(out) = out else {
        println!("cargo:warning=no git tag {tag}: peerparty.exe's build number is 0");
        return (0, String::new());
    };
    // v0.1.0-5-gabc1234
    let text = String::from_utf8_lossy(&out.stdout);
    // The whole description (tag, commits since, commit) for the hook's version presence.
    if !text.trim().is_empty() {
        println!("cargo:rustc-env=PEERPARTY_DESCRIBE={}", text.trim());
    }
    let clean = text.trim().trim_end_matches("-dirty");
    (
        clean
            .rsplit('-')
            .nth(1)
            .and_then(|n| n.parse().ok())
            .unwrap_or(0),
        text.trim().to_string(),
    )
}

/// Resolves `(git_dir, common_dir)` for both normal clones (`.git/` directory) and
/// linked worktrees (`.git` file containing `gitdir: ...` plus an optional `commondir`).
fn resolve_git_dirs(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some((dot_git.clone(), dot_git));
    }
    if !dot_git.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let raw_dir = content.trim().strip_prefix("gitdir:")?.trim();
    if raw_dir.is_empty() {
        return None;
    }
    let git_dir = PathBuf::from(raw_dir);
    let git_dir = if git_dir.is_absolute() {
        git_dir
    } else {
        normalized(&root.join(git_dir))
    };
    let common_dir = std::fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|rel| {
            let p = PathBuf::from(rel);
            if p.is_absolute() {
                p
            } else {
                normalized(&git_dir.join(p))
            }
        })
        .unwrap_or_else(|| git_dir.clone());
    Some((git_dir, common_dir))
}

/// rc.exe from the Windows SDK, through winresource: a build dependency only where the
/// build itself runs on Windows (build.rs is built for the building system).
#[cfg(windows)]
fn compile_resource(out: &Path, path: &Path, inputs: &[&Path]) {
    // winresource 0.1.34 on MSVC compiles `OUT_DIR/main_res.res` and links it via
    // `cargo:rustc-link-arg=<path>` (not `resource.lib` / `rustc-link-lib=static=resource`).
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let res = out.join("main_res.res");
        let up_to_date = std::fs::metadata(&res)
            .ok()
            .filter(|m| m.is_file() && m.len() > 0)
            .and_then(|m| m.modified().ok())
            .is_some_and(|out_mtime| {
                inputs.iter().all(|p| {
                    std::fs::metadata(p)
                        .and_then(|m| m.modified())
                        .is_ok_and(|src_mtime| out_mtime >= src_mtime)
                })
            });
        if up_to_date {
            println!("cargo:rustc-link-arg={}", res.display());
            return;
        }
    }
    winresource::WindowsResource::new()
        .set_resource_file(path.to_str().expect("version.rc path is UTF-8"))
        .compile()
        .expect("compiling the version resource (rc.exe from the Windows SDK)");
}

/// Built for Windows elsewhere: no resource compiler here, so no icon or version info.
#[cfg(not(windows))]
fn compile_resource(_out: &Path, _path: &Path, _inputs: &[&Path]) {
    println!("cargo:warning=peerparty.exe built off Windows has no icon or version resource");
}

/// Runs as the user who started it (never asks for elevation, and Windows' installer
/// detection leaves it alone), and names the Windows versions it was built for. DPI
/// awareness is set in code (`host`, and the window's own), not here.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="PeerParty.peerparty" version="1.0.0.0"/>
  <description>PeerParty</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
    </application>
  </compatibility>
</assembly>
"#;
