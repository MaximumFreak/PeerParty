pub mod hooks;
pub mod icon;
pub mod version;
pub mod workspace;

use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// No console window for a program the build runs: started from a build with no
/// console (an editor, a test runner), one would flash on screen. Its output is still
/// read through pipes, and what it starts shares its hidden console.
pub fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// `p` with its `.` and `..` components worked out, as written (no `\\?\` prefix, which
/// `canonicalize` would add and not every tool takes).
pub fn normalized(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Writes `bytes` to `path` only when `path` does not exist or its contents differ,
/// preserving mtimes so downstream steps (`rc.exe`, `embed`) stay up to date.
pub fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    std::fs::write(path, bytes)
}
