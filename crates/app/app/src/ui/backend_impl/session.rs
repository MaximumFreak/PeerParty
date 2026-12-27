//! Session spawning, invite signaling, bounded child stderr capture,
//! and post-run log analysis helpers for [`super::AppBackendImpl`].

use peerparty_shell_ui::backend::{LaunchArgsRequest, RunLogAnalysisRequest};
use peerparty_sys::diagnostics::RunDiagnosis;

const MAX_SESSION_STDERR_BYTES: usize = 256 * 1024;

pub(super) fn build_launch_args(req: LaunchArgsRequest<'_>) -> Vec<String> {
    let _ = req;
    Vec::new()
}

pub(super) fn crt_quote(arg: &str) -> String {
    crate::crt_quote(arg)
}

pub(super) fn spawn_session(
    args: Vec<String>,
    on_exit: Box<dyn FnOnce(Option<i32>, String) + Send>,
) -> Result<u32, std::io::Error> {
    let exe = std::env::current_exe().map_err(std::io::Error::other)?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--why")
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    cmd.env(
        peerparty_protocol::env::LAUNCHER_PID,
        std::process::id().to_string(),
    );
    let mut child = crate::platform::quiet(&mut cmd).spawn()?;
    let pid = child.id();
    std::thread::spawn(move || {
        let stderr = child
            .stderr
            .take()
            .map(|pipe| read_bounded_stderr(pipe, MAX_SESSION_STDERR_BYTES))
            .unwrap_or_default();
        let code = child.wait().ok().and_then(|s| s.code());
        on_exit(code, stderr);
    });
    Ok(pid)
}

pub(super) fn signal_invite(accept: bool) -> bool {
    crate::signal_invite(accept).unwrap_or(false)
}

pub(super) fn analyze_run_logs(req: RunLogAnalysisRequest<'_>) -> Option<RunDiagnosis> {
    let RunLogAnalysisRequest {
        exe,
        started,
        dur,
        code,
        stderr,
        official_servers,
        user_closed,
    } = req;
    let log_dir = crate::platform::logs_dir();
    let logs = peerparty_sys::diagnostics::find_run_logs(&log_dir, exe, started);
    Some(peerparty_sys::diagnostics::analyze_logs(
        &logs,
        code,
        stderr,
        dur,
        official_servers,
        user_closed,
    ))
}

/// Drains `reader` to EOF so the child never hits `EPIPE` or blocks on a full pipe,
/// while retaining at most the trailing `max_bytes` so `peerparty-why:` lines and
/// recent errors are preserved without unbounded memory growth.
fn read_bounded_stderr(mut reader: impl std::io::Read, max_bytes: usize) -> String {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let trim_at = max_bytes.saturating_mul(2);
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if max_bytes > 0 && buf.len() > trim_at {
                    let drop_n = buf.len() - max_bytes;
                    buf.drain(..drop_n);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if max_bytes == 0 {
        return String::new();
    }
    if buf.len() > max_bytes {
        let drop_n = buf.len() - max_bytes;
        buf.drain(..drop_n);
    }
    // Skip any orphaned UTF-8 continuation bytes left at the front after trimming.
    let start = buf
        .iter()
        .position(|&b| (b & 0xC0) != 0x80)
        .unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_bounded_stderr_keeps_tail_and_utf8_boundary() {
        let small = b"peerparty: ok\n";
        assert_eq!(read_bounded_stderr(&small[..], 64), "peerparty: ok\n");

        let mut big = "a".repeat(200);
        big.push_str("peerparty-why: exit\t1\n");
        let out = read_bounded_stderr(big.as_bytes(), 32);
        assert!(out.len() <= 32);
        assert!(out.ends_with("peerparty-why: exit\t1\n"));

        // Multi-byte UTF-8 boundary: trimming mid-character skips continuation bytes cleanly.
        let utf8 = format!("{}étail", "x".repeat(20));
        let trimmed = read_bounded_stderr(utf8.as_bytes(), 5);
        assert_eq!(trimmed, "tail");
    }
}
