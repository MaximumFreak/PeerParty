//! HTTPS GET, POST, and file downloads through the system's curl: its
//! certificates and proxy settings, as WinHTTP's are on Windows. SteamOS and the
//! common desktop systems have it.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Builds a `curl` command stripped of Steam/AppImage linker overrides (`LD_PRELOAD`,
/// `LD_LIBRARY_PATH`) so the system binary loads its own TLS/libcurl libraries cleanly
/// and doesn't emit `ld.so` wrong-ELF-class noise to stderr under SteamOS Gaming Mode.
fn curl_cmd() -> Command {
    let mut cmd = Command::new("curl");
    cmd.env_remove("LD_PRELOAD").env_remove("LD_LIBRARY_PATH");
    cmd
}

/// Extracts the actual `curl` failure message from stderr, ignoring dynamic-loader noise
/// (such as `ERROR: ld.so: ... cannot be preloaded ...`) that can precede it.
fn curl_error(stderr: &str) -> String {
    let meaningful = |l: &&str| {
        let t = l.trim();
        !t.is_empty() && !t.starts_with("ERROR: ld.so:") && !t.starts_with("ld.so:")
    };
    stderr
        .lines()
        .rfind(|l| l.trim().starts_with("curl:"))
        .or_else(|| stderr.lines().rfind(meaningful))
        .or_else(|| stderr.lines().rfind(|l| !l.trim().is_empty()))
        .unwrap_or("curl failed")
        .trim()
        .to_string()
}

pub use crate::HttpError;

fn os_err(what: &'static str, source: std::io::Error) -> HttpError {
    HttpError::Os { what, source }
}

fn curl_https_args(
    url: &str,
    accept: &str,
    max: u64,
    connect_timeout: Option<&str>,
    max_time: &str,
) -> Vec<String> {
    let mut args = vec![
        "--silent".into(),
        "--show-error".into(),
        "--fail".into(),
        "--location".into(),
        "--max-redirs".into(),
        "5".into(),
        "--proto".into(),
        "=https".into(),
        "--proto-redir".into(),
        "=https".into(),
    ];
    if let Some(timeout) = connect_timeout {
        args.push("--connect-timeout".into());
        args.push(timeout.into());
    }
    args.extend([
        "--max-time".into(),
        max_time.into(),
        "--max-filesize".into(),
        max.to_string(),
        "--user-agent".into(),
        format!("PeerParty/{}", env!("CARGO_PKG_VERSION")),
        "--header".into(),
        format!("Accept: {accept}"),
        "--header".into(),
        "Cache-Control: no-cache".into(),
        "--".into(),
        url.into(),
    ]);
    args
}

fn validate_https_url(url: &str) -> Result<(), HttpError> {
    if !url.starts_with("https://") {
        return Err(HttpError::OnlyHttps);
    }
    if url
        .chars()
        .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(HttpError::InvalidUrl);
    }
    Ok(())
}

fn get_args(url: &str, accept: &str, max: usize) -> Result<Vec<String>, HttpError> {
    validate_https_url(url)?;
    if accept.contains(['\0', '\r', '\n']) {
        return Err(HttpError::InvalidHeader);
    }
    Ok(curl_https_args(url, accept, max as u64, None, "30"))
}

fn kill_and_reap(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Performs an HTTPS GET request via `curl` and returns up to `max` response bytes.
pub fn get(url: &str, accept: &str, max: usize) -> Result<Vec<u8>, HttpError> {
    let args = get_args(url, accept, max)?;
    let mut child = curl_cmd()
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| os_err("curl", e))?;
    let Some(stdout) = child.stdout.take() else {
        kill_and_reap(&mut child);
        return Err(HttpError::Curl("curl stdout unavailable".into()));
    };
    let stderr = child.stderr.take();
    let cap = (max as u64).saturating_add(1);
    let (body_buf, err_buf, status) = std::thread::scope(|s| {
        let stderr_h = stderr.map(|se| {
            s.spawn(move || {
                let mut err = String::new();
                let _ = se.take(4096).read_to_string(&mut err);
                err
            })
        });
        let mut buf = Vec::new();
        let read_res = stdout.take(cap).read_to_end(&mut buf);
        if buf.len() > max || read_res.is_err() {
            let _ = child.kill();
        }
        let status = child.wait();
        let err = stderr_h.and_then(|h| h.join().ok()).unwrap_or_default();
        (read_res.map(|_| buf), err, status)
    });
    let status = status.map_err(|e| os_err("curl wait", e))?;
    let out = body_buf.map_err(|e| os_err("curl stdout", e))?;
    if out.len() > max {
        return Err(HttpError::AnswerTooLong);
    }
    if !status.success() {
        return Err(HttpError::Curl(curl_error(&err_buf)));
    }
    Ok(out)
}

/// Streams an HTTPS GET response directly to `dest` via `curl`, reporting `(downloaded, None)`
/// and killing the child process promptly when `cancelled` is set.
pub fn download_to_file(
    url: &str,
    dest: &Path,
    max: u64,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    cancelled: &AtomicBool,
) -> Result<u64, HttpError> {
    validate_https_url(url)?;
    let args = curl_https_args(url, "application/octet-stream", max, Some("15"), "600");
    let mut child = curl_cmd()
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| os_err("curl", e))?;

    let Some(mut stdout) = child.stdout.take() else {
        kill_and_reap(&mut child);
        return Err(HttpError::Curl("curl stdout unavailable".into()));
    };
    let stderr = child.stderr.take();
    let file_res = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dest)
    };
    let file = match file_res {
        Ok(file) => file,
        Err(e) => {
            kill_and_reap(&mut child);
            drop(stderr);
            return Err(os_err("create", e));
        }
    };
    struct PartialCleanup<'a>(&'a Path, bool);
    impl Drop for PartialCleanup<'_> {
        fn drop(&mut self) {
            if self.1 {
                let _ = std::fs::remove_file(self.0);
            }
        }
    }
    let mut partial_guard = PartialCleanup(dest, true);
    let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;

    let pid = child.id();
    // Keeps the watchdog from signaling a recycled PID after `child.wait()` reaps it.
    let watchdog = (
        peerparty_base::sync::Mutex::new(true),
        peerparty_base::sync::Condvar::new(),
    );
    let stop_watchdog = || {
        let mut alive = watchdog.0.lock();
        *alive = false;
        watchdog.1.notify_all();
    };
    let abort_child = |child: &mut std::process::Child| {
        stop_watchdog();
        kill_and_reap(child);
    };

    let (result, err_buf) = std::thread::scope(|s| {
        let stderr_h = stderr.map(|se| {
            s.spawn(move || {
                let mut err_buf = String::new();
                let _ = se.take(4096).read_to_string(&mut err_buf);
                err_buf
            })
        });
        let watchdog_h = s.spawn(|| {
            let mut alive = watchdog.0.lock();
            while *alive {
                if cancelled.load(Ordering::Relaxed) {
                    // SAFETY: `*alive` is `true` while holding `watchdog.0`, so `child`
                    // has not been reaped yet and `pid` cannot have been recycled.
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGKILL);
                    }
                    break;
                }
                let (next, _) = watchdog
                    .1
                    .wait_timeout(alive, std::time::Duration::from_millis(50));
                alive = next;
            }
        });

        let dl_res: Result<Option<u64>, HttpError> = (|| {
            loop {
                if cancelled.load(Ordering::Relaxed) {
                    drop(writer);
                    abort_child(&mut child);
                    return Err(HttpError::Cancelled);
                }
                let n = match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        drop(writer);
                        abort_child(&mut child);
                        return Err(os_err("read", e));
                    }
                };
                downloaded += n as u64;
                if downloaded > max {
                    drop(writer);
                    abort_child(&mut child);
                    return Err(HttpError::DownloadTooLarge);
                }
                let Some(chunk) = buf.get(..n) else {
                    break;
                };
                if let Err(e) = writer.write_all(chunk) {
                    drop(writer);
                    abort_child(&mut child);
                    return Err(os_err("write", e));
                }
                on_progress(downloaded, None);
            }

            if let Err(e) = writer.flush() {
                drop(writer);
                abort_child(&mut child);
                return Err(os_err("flush", e));
            }
            drop(writer);
            stop_watchdog();
            let status = child.wait().map_err(|e| os_err("curl wait", e))?;
            if cancelled.load(Ordering::Relaxed) {
                return Err(HttpError::Cancelled);
            }
            if !status.success() {
                return Ok(None);
            }
            Ok(Some(downloaded))
        })();
        stop_watchdog();
        let _ = watchdog_h.join();
        let err_buf = stderr_h.and_then(|h| h.join().ok()).unwrap_or_default();
        (dl_res, err_buf)
    });
    match result {
        Ok(None) => Err(HttpError::Curl(curl_error(&err_buf))),
        Ok(Some(bytes)) => {
            partial_guard.1 = false;
            Ok(bytes)
        }
        Err(e) => Err(e),
    }
}

#[cfg(any(unix, test))]
fn format_curl_headers(headers: &[(&str, &str)]) -> Result<String, HttpError> {
    let cap = headers
        .iter()
        .map(|(k, v)| k.len() + v.len() + 14)
        .sum::<usize>()
        + 35;
    let mut cfg_text = String::with_capacity(cap);
    for (k, v) in headers {
        if k.contains(['\0', '\r', '\n', '"', '\\']) || v.contains(['\0', '\r', '\n', '"', '\\']) {
            return Err(HttpError::InvalidHeader);
        }
        cfg_text.push_str("header = \"");
        cfg_text.push_str(k);
        cfg_text.push_str(": ");
        cfg_text.push_str(v);
        cfg_text.push_str("\"\n");
    }
    cfg_text.push_str("header = \"Cache-Control: no-cache\"\n");
    Ok(cfg_text)
}

/// Performs an HTTPS POST request via `curl` using a `0600` temp config for headers.
#[cfg(unix)]
pub fn post(
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    max: usize,
) -> Result<Vec<u8>, HttpError> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::AtomicU64;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    validate_https_url(url)?;
    let cfg_text = format_curl_headers(headers)?;

    // Put headers (including any Authorization bearer token) in a 0600 temp config file
    // inside the user's private runtime dir rather than argv or predictable /tmp paths.
    let rand = u64::from_le_bytes(peerparty_base::random_array::<8>());
    let cfg_path = peerparty_rt::os::linux::runtime_dir().join(format!(
        "peerparty-http-{}-{}-{rand:016x}.cfg",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    struct Guard(std::path::PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _guard = Guard(cfg_path.clone());
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&cfg_path)
            .map_err(|e| os_err("http config", e))?;
        f.write_all(cfg_text.as_bytes())
            .map_err(|e| os_err("http config", e))?;
    }

    let mut child = curl_cmd()
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--proto",
            "=https",
            "--max-time",
            "30",
        ])
        .arg("--max-filesize")
        .arg(max.to_string())
        .arg("--user-agent")
        .arg(format!("PeerParty/{}", env!("CARGO_PKG_VERSION")))
        .arg("--config")
        .arg(&cfg_path)
        .args(["--request", "POST", "--data-binary", "@-"])
        .arg("--")
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| os_err("curl", e))?;
    let stdin = child.stdin.take();
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        kill_and_reap(&mut child);
        return Err(HttpError::Curl("curl stdout unavailable".into()));
    };
    let stderr = child.stderr.take();
    let cap = (max as u64).saturating_add(1);
    let (write_err, body_buf, err_buf, status) = std::thread::scope(|s| {
        let stdin_h = stdin.map(|mut si| {
            s.spawn(move || match si.write_all(body) {
                Ok(()) => None,
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => None,
                Err(e) => Some(e),
            })
        });
        let stderr_h = stderr.map(|se| {
            s.spawn(move || {
                let mut err = String::new();
                let _ = se.take(4096).read_to_string(&mut err);
                err
            })
        });
        let mut buf = Vec::new();
        let read_res = stdout.take(cap).read_to_end(&mut buf);
        if buf.len() > max || read_res.is_err() {
            let _ = child.kill();
        }
        let status = child.wait();
        let w_err = stdin_h.and_then(|h| h.join().ok()).flatten();
        let err = stderr_h.and_then(|h| h.join().ok()).unwrap_or_default();
        (w_err, read_res.map(|_| buf), err, status)
    });
    if let Some(e) = write_err {
        return Err(os_err("curl stdin", e));
    }
    let status = status.map_err(|e| os_err("curl wait", e))?;
    let out = body_buf.map_err(|e| os_err("curl stdout", e))?;
    if out.len() > max {
        return Err(HttpError::AnswerTooLong);
    }
    if !status.success() {
        return Err(HttpError::Curl(curl_error(&err_buf)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_error_skips_ld_preload_noise() {
        let stderr = "\
ERROR: ld.so: object '/home/user/.local/share/Steam/steamrt32/gameoverlayrenderer.so' from LD_PRELOAD cannot be preloaded (wrong ELF class: ELFCLASS32): ignored.
curl: (22) The requested URL returned error: 401
";
        assert_eq!(
            curl_error(stderr),
            "curl: (22) The requested URL returned error: 401"
        );
        assert_eq!(curl_error(""), "curl failed");
    }

    #[test]
    fn get_args_enforces_https_only_redirects_and_validates_headers() {
        let args = get_args("https://example.com/release.json", "application/json", 1024).unwrap();
        let has_pair = |flag: &str, val: &str| args.windows(2).any(|w| w[0] == flag && w[1] == val);
        assert!(has_pair("--proto", "=https"));
        assert!(has_pair("--proto-redir", "=https"));
        assert!(has_pair("--max-redirs", "5"));
        assert!(get_args("http://example.com/", "application/json", 1024).is_err());
        assert!(
            get_args(
                "https://example.com/",
                "application/json\r\nX-Evil: 1",
                1024
            )
            .is_err()
        );
        assert!(get_args("https://example.com/", "application/json\0", 1024).is_err());
    }

    #[test]
    fn format_curl_headers_matches_expected_output_and_rejects_injection() {
        let Ok(cfg) =
            format_curl_headers(&[("Accept", "application/json"), ("X-Custom", "value-1")])
        else {
            panic!("expected valid curl header config");
        };
        assert_eq!(
            cfg,
            "header = \"Accept: application/json\"\nheader = \"X-Custom: value-1\"\nheader = \"Cache-Control: no-cache\"\n"
        );
        assert!(format_curl_headers(&[("X-Bad", "a\nb")]).is_err());
        assert!(format_curl_headers(&[("X-Bad", "a\"b")]).is_err());
        assert!(format_curl_headers(&[("X-Bad\\k", "v")]).is_err());
    }
}
