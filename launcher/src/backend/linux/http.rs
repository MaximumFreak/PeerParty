//! HTTPS GET and file downloads for updates (update.rs), through the system's curl: its
//! certificates and proxy settings, as WinHTTP's are on Windows. SteamOS and the
//! common desktop systems have it.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

pub fn get(url: &str, accept: &str, max: usize) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err("only https".into());
    }
    let out = Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--location", "--proto", "=https", "--max-time", "30"])
        .arg("--max-filesize")
        .arg(max.to_string())
        .arg("--user-agent")
        .arg(format!("PeerParty/{}", env!("CARGO_PKG_VERSION")))
        .arg("--header")
        .arg(format!("Accept: {accept}"))
        .arg("--header")
        .arg("Cache-Control: no-cache")
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().find(|l| !l.trim().is_empty()).unwrap_or("curl failed").trim().to_string());
    }
    if out.stdout.len() > max {
        return Err("the answer is too long".into());
    }
    Ok(out.stdout)
}

/// Streams an HTTPS GET response directly to `dest` via `curl`, reporting `(downloaded, None)`
/// and killing the child process promptly when `cancelled` is set.
pub fn download_to_file(
    url: &str,
    dest: &Path,
    max: u64,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    cancelled: &AtomicBool,
) -> Result<u64, String> {
    if !url.starts_with("https://") {
        return Err("only https".into());
    }
    let mut child = Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--location", "--max-redirs", "5", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "15", "--max-time", "600"])
        .arg("--max-filesize")
        .arg(max.to_string())
        .arg("--user-agent")
        .arg(format!("PeerParty/{}", env!("CARGO_PKG_VERSION")))
        .arg("--header")
        .arg("Accept: application/octet-stream")
        .arg("--header")
        .arg("Cache-Control: no-cache")
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;

    let mut stdout = child.stdout.take().ok_or("curl stdout unavailable")?;
    let stderr_handle = child.stderr.take().map(|se| {
        std::thread::spawn(move || {
            let mut err_buf = String::new();
            let _ = se.take(4096).read_to_string(&mut err_buf);
            err_buf
        })
    });
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dest)
    }
    .map_err(|e| {
        let _ = child.kill();
        let _ = child.wait();
        format!("create: {e}")
    })?;
    let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;

    loop {
        if cancelled.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cancelled".into());
        }
        let n = match stdout.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("read: {e}"));
            }
        };
        downloaded += n as u64;
        if downloaded > max {
            let _ = child.kill();
            let _ = child.wait();
            return Err("the download is too large".into());
        }
        if let Err(e) = writer.write_all(&buf[..n]) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("write: {e}"));
        }
        on_progress(downloaded, None);
    }

    writer.flush().map_err(|e| format!("flush: {e}"))?;
    drop(writer);
    let status = child.wait().map_err(|e| format!("curl wait: {e}"))?;
    let err_buf = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    if !status.success() {
        return Err(err_buf.lines().find(|l| !l.trim().is_empty()).unwrap_or("curl failed").trim().to_string());
    }
    Ok(downloaded)
}
