//! Appliance systemd unit/drop-in generation, Plasma/Gamescope session switching, and fallbacks.

use std::borrow::Cow;

use super::*;

/// Formats an executable path for a Freedesktop `.desktop` `Exec=` field (`%` escaped as
/// `%%`, quoted and escaped when containing whitespace or reserved characters).
pub(crate) fn desktop_exec_arg(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let escaped_pct = if raw.contains('%') {
        Cow::Owned(raw.replace('%', "%%"))
    } else {
        Cow::Borrowed(raw.as_ref())
    };
    let needs_quote = escaped_pct.is_empty()
        || escaped_pct.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\''
                        | '\\'
                        | '>'
                        | '<'
                        | '~'
                        | '|'
                        | '&'
                        | ';'
                        | '$'
                        | '*'
                        | '?'
                        | '#'
                        | '('
                        | ')'
                        | '`'
                )
        });
    if needs_quote {
        let mut out = String::with_capacity(escaped_pct.len() + 2);
        out.push('"');
        for c in escaped_pct.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    } else {
        escaped_pct.into_owned()
    }
}

/// Builds the hidden XDG autostart `.desktop` entry that invokes `exe --resume-handoff`.
pub fn autostart_desktop_content(exe: &Path) -> String {
    let exec_bin = desktop_exec_arg(exe);
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty Multi-Display Handoff\n\
         Exec={exec_bin} --resume-handoff\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-KDE-autostart-phase=0\n"
    )
}

/// Formats `exe --resume-handoff` for a systemd `ExecStart=` directive (`%` escaped as `%%`,
/// `$` escaped as `$$`, quoted when the path contains whitespace or special characters).
pub fn systemd_exec_start(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let escaped_pct = if raw.contains('%') {
        Cow::Owned(raw.replace('%', "%%"))
    } else {
        Cow::Borrowed(raw.as_ref())
    };
    let needs_quote = escaped_pct.is_empty()
        || escaped_pct
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ';' | '$'));
    let mut out = if needs_quote {
        let mut out = String::with_capacity(escaped_pct.len() + 2 + " --resume-handoff".len());
        out.push('"');
        for c in escaped_pct.chars() {
            if c == '$' {
                out.push_str("$$");
                continue;
            }
            if matches!(c, '"' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    } else {
        let mut out = String::with_capacity(escaped_pct.len() + " --resume-handoff".len());
        out.push_str(&escaped_pct);
        out
    };
    out.push_str(" --resume-handoff");
    out
}

/// Drop-in content that cleanly skips a Plasma desktop chrome unit while PeerParty's
/// tmpfs handoff sentinel exists (using `ConditionPathExists=!` so parent targets never fail).
pub fn appliance_dropin_content() -> String {
    format!("[Unit]\nConditionPathExists=!%t/{APPLIANCE_SENTINEL_FILENAME}\n")
}

/// Transient systemd user unit that runs `--resume-handoff` immediately after KWin starts.
///
/// Uses `Type=simple` (so `plasma-core.target` and `plasma-workspace-wayland.target` reach
/// `active` immediately instead of blocking session/shutdown services for the whole run) and
/// `KillMode=none` (so a `daemon-reload` or session teardown can never kill `--resume-handoff`
/// mid-return-to-Gaming-Mode).
pub fn appliance_service_content(exe: &Path) -> String {
    let exec = systemd_exec_start(exe);
    format!(
        "[Unit]\n\
         Description=PeerParty Multi-Display Appliance Handoff\n\
         After=plasma-kwin_wayland.service\n\
         ConditionPathExists=%t/{APPLIANCE_SENTINEL_FILENAME}\n\
         \n\
         [Service]\n\
         Type=simple\n\
         KillMode=none\n\
         ExecStart={exec}\n\
         ExecStopPost=-/bin/rm -f %t/{APPLIANCE_SENTINEL_FILENAME}\n"
    )
}

/// Installs transient tmpfs runtime drop-ins and `peerparty-handoff.service` under
/// `runtime_dir` (`$XDG_RUNTIME_DIR`). Returns the list of written paths for diagnostic
/// logging. Never writes outside `runtime_dir` and auto-clears on reboot.
pub fn install_appliance_runtime(
    runtime_dir: &Path,
    exe: &Path,
    extra_suppressed: &[&str],
) -> Result<Vec<PathBuf>, HandoffError> {
    let mut created = Vec::new();
    let sentinel = runtime_dir.join(APPLIANCE_SENTINEL_FILENAME);
    fs::write(&sentinel, format!("pid={}\n", std::process::id()))
        .map_err(|e| HandoffError::io(&sentinel, e))?;
    created.push(sentinel);

    let res = (|| -> Result<(), HandoffError> {
        let _ = fs::remove_file(runtime_dir.join(CURTAIN_DISMISS_FILENAME));

        let sd_user = runtime_dir.join("systemd").join("user");
        fs::create_dir_all(&sd_user).map_err(|e| HandoffError::io(&sd_user, e))?;

        let dropin_body = appliance_dropin_content();
        for unit in APPLIANCE_SUPPRESSED_UNITS
            .iter()
            .chain(extra_suppressed.iter())
        {
            let dir = sd_user.join(format!("{unit}.d"));
            fs::create_dir_all(&dir).map_err(|e| HandoffError::io(&dir, e))?;
            let conf = dir.join(APPLIANCE_DROPIN_NAME);
            fs::write(&conf, &dropin_body).map_err(|e| HandoffError::io(&conf, e))?;
            created.push(conf);
        }

        let svc = sd_user.join(APPLIANCE_SERVICE_NAME);
        fs::write(&svc, appliance_service_content(exe)).map_err(|e| HandoffError::io(&svc, e))?;
        created.push(svc);

        for wants in APPLIANCE_TARGET_WANTS {
            let wdir = sd_user.join(wants);
            fs::create_dir_all(&wdir).map_err(|e| HandoffError::io(&wdir, e))?;
            let link = wdir.join(APPLIANCE_SERVICE_NAME);
            let _ = fs::remove_file(&link);
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(format!("../{APPLIANCE_SERVICE_NAME}"), &link)
                    .map_err(|e| HandoffError::io(&link, e))?;
            }
            #[cfg(not(unix))]
            {
                fs::write(&link, format!("../{APPLIANCE_SERVICE_NAME}\n"))
                    .map_err(|e| HandoffError::io(&link, e))?;
            }
            created.push(link);
        }
        Ok(())
    })();
    if let Err(err) = res {
        cleanup_appliance_runtime(runtime_dir, extra_suppressed);
        return Err(err);
    }
    Ok(created)
}

/// Removes the transient `peerparty-handoff.service` and its `.wants/` links so it cannot
/// re-trigger while the handoff session is running.
pub fn remove_appliance_service(runtime_dir: &Path) {
    let sd_user = runtime_dir.join("systemd").join("user");
    for wants in APPLIANCE_TARGET_WANTS {
        let wdir = sd_user.join(wants);
        let _ = fs::remove_file(wdir.join(APPLIANCE_SERVICE_NAME));
        let _ = fs::remove_dir(&wdir);
    }
    let _ = fs::remove_file(sd_user.join(APPLIANCE_SERVICE_NAME));
}

/// Removes a legacy runtime `/dev/null` mask symlink for `plasma-kscreen-osd.service`
/// directly on disk without invoking `systemctl --user unmask` (which triggers an implicit
/// `daemon-reload` while `--resume-handoff` is exiting).
pub fn remove_legacy_kscreen_osd_mask(runtime_dir: &Path) -> bool {
    let mask = runtime_dir
        .join("systemd")
        .join("user")
        .join("plasma-kscreen-osd.service");
    if let Ok(target) = fs::read_link(&mask)
        && target == Path::new("/dev/null")
    {
        return fs::remove_file(&mask).is_ok();
    }
    false
}

/// Removes all transient Bare KWin Appliance tmpfs files under `runtime_dir` (sentinel,
/// curtain dismiss signal, unit drop-ins, and `peerparty-handoff.service`).
pub fn cleanup_appliance_runtime(runtime_dir: &Path, extra_suppressed: &[&str]) {
    let _ = fs::remove_file(runtime_dir.join(APPLIANCE_SENTINEL_FILENAME));
    let _ = fs::remove_file(runtime_dir.join(CURTAIN_DISMISS_FILENAME));
    remove_appliance_service(runtime_dir);
    let _ = remove_legacy_kscreen_osd_mask(runtime_dir);
    let sd_user = runtime_dir.join("systemd").join("user");
    for unit in APPLIANCE_SUPPRESSED_UNITS
        .iter()
        .chain(extra_suppressed.iter())
    {
        let dir = sd_user.join(format!("{unit}.d"));
        let _ = fs::remove_file(dir.join(APPLIANCE_DROPIN_NAME));
        let _ = fs::remove_dir(&dir);
    }
}

/// Resolves the executable path written into the autostart entry: prefers `$APPIMAGE` when
/// running as an AppImage (where `current_exe()` points into an ephemeral FUSE mount),
/// rejecting paths containing newlines.
pub fn handoff_exec_path(
    appimage_env: Option<&Path>,
    current_exe: Option<&Path>,
) -> Option<PathBuf> {
    let clean = |p: &Path| {
        let s = p.to_string_lossy();
        !s.is_empty() && !s.contains(['\r', '\n'])
    };
    appimage_env
        .filter(|p| (p.is_absolute() || p.to_string_lossy().starts_with('/')) && clean(p))
        .map(Path::to_path_buf)
        .or_else(|| current_exe.filter(|p| clean(p)).map(Path::to_path_buf))
}

/// Ordered list of `(program, arg)` session-switch commands to try.
///
/// Prefers `steamosctl` (SteamOS 3.8+/3.9+, which switches to the default Plasma Wayland
/// Desktop Mode instead of legacy X11) and falls back to `steamos-session-select` on older
/// SteamOS / handheld distros.
pub fn session_switch_commands(
    has_steamosctl: bool,
    has_session_select: bool,
    to_desktop: bool,
) -> Vec<(&'static str, &'static str)> {
    let mut cmds = Vec::with_capacity(2);
    if has_steamosctl {
        cmds.push((
            "steamosctl",
            if to_desktop {
                "switch-to-desktop-mode"
            } else {
                "switch-to-game-mode"
            },
        ));
    }
    if has_session_select {
        cmds.push((
            "steamos-session-select",
            if to_desktop { "plasma" } else { "gamescope" },
        ));
    }
    cmds
}

/// Searches `$PATH` and standard SteamOS paths for an executable named `name`.
#[cfg(unix)]
pub(super) fn find_executable(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_exec = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
    };
    for dir in ["/usr/bin", "/usr/local/bin", "/bin"] {
        let p = Path::new(dir).join(name);
        if is_exec(&p) {
            return Some(p);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join(name);
            if is_exec(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// Returns true when this SteamOS/handheld installation has `steamosctl` or
/// `steamos-session-select` available for passwordless Gaming Mode <-> Plasma handoff.
pub fn can_handoff_to_plasma() -> bool {
    #[cfg(unix)]
    {
        find_executable("steamosctl").is_some()
            || find_executable("steamos-session-select").is_some()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Logs a handoff diagnostic line to both stderr and `peerparty-shell-*.log`.
#[cfg(unix)]
pub(super) fn handoff_log(msg: &str) {
    eprintln!("peerparty: {msg}");
    peerparty_rt::logging::shell_note(msg);
}

/// Runs `systemctl --user daemon-reload` and logs its exit status so `systemd --user`
/// picks up (or unloads) tmpfs runtime drop-ins, `peerparty-handoff.service`, and XDG
/// autostart entries while staying alive across Gaming Mode <-> Plasma transitions.
#[cfg(unix)]
pub(super) fn reload_systemd_user(context: &str) {
    let Some(systemctl) = find_executable("systemctl") else {
        handoff_log(&format!(
            "handoff[{context}]: systemctl not found; skipped daemon-reload"
        ));
        return;
    };
    match std::process::Command::new(&systemctl)
        .args(["--user", "daemon-reload"])
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let detail = err.trim();
            if detail.is_empty() {
                handoff_log(&format!(
                    "handoff[{context}]: systemctl --user daemon-reload -> {}",
                    out.status
                ));
            } else {
                handoff_log(&format!(
                    "handoff[{context}]: systemctl --user daemon-reload -> {} ({detail})",
                    out.status
                ));
            }
        }
        Err(e) => handoff_log(&format!(
            "handoff[{context}]: systemctl --user daemon-reload error: {e}"
        )),
    }
}

/// Logs `systemctl --user is-active` states for key Plasma/Steam units for field diagnostics.
#[cfg(unix)]
pub(super) fn log_systemd_unit_states(context: &str, units: &[&str]) {
    let Some(systemctl) = find_executable("systemctl") else {
        return;
    };
    let mut parts = Vec::with_capacity(units.len());
    for &unit in units {
        let state = std::process::Command::new(&systemctl)
            .args(["--user", "is-active", unit])
            .stdin(std::process::Stdio::null())
            .output()
            .map(|o| {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if s.is_empty() {
                    format!("exit({})", o.status)
                } else {
                    s
                }
            })
            .unwrap_or_else(|_| "err".into());
        parts.push(format!("{unit}={state}"));
    }
    handoff_log(&format!("handoff[{context}]: units: {}", parts.join(", ")));
}

#[cfg(unix)]
pub(super) fn restore_plasmashell_fallback() {
    reload_systemd_user("restore-desktop");
    let Some(systemctl) = find_executable("systemctl") else {
        return;
    };
    handoff_log("handoff: restoring plasma-plasmashell.service so desktop stays usable");
    match std::process::Command::new(&systemctl)
        .args(["--user", "start", "plasma-plasmashell.service"])
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            handoff_log(&format!(
                "handoff: start plasma-plasmashell.service -> {} (stderr={:?})",
                out.status,
                err.trim()
            ));
        }
        Err(e) => handoff_log(&format!(
            "handoff: start plasma-plasmashell.service error: {e}"
        )),
    }
}

/// Fallback Plasma logout via KDE's `org.kde.Shutdown` D-Bus service (or `loginctl
/// terminate-session`) when `steamosctl switch-to-game-mode` returns 0 without tearing
/// down KWin (e.g. when `plasmashell` was suppressed during Bare KWin Appliance mode).
#[cfg(unix)]
pub(super) fn kde_logout_fallback() {
    for (prog, args) in [
        ("qdbus6", &["org.kde.Shutdown", "/Shutdown", "logout"][..]),
        (
            "qdbus",
            &["org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown.logout"][..],
        ),
    ] {
        let Some(bin) = find_executable(prog) else {
            continue;
        };
        handoff_log(&format!(
            "handoff: trying KDE logout fallback: {prog} {}",
            args.join(" ")
        ));
        match std::process::Command::new(&bin)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                handoff_log(&format!(
                    "handoff: {prog} -> {} (stdout={:?}, stderr={:?})",
                    out.status,
                    stdout.trim(),
                    stderr.trim()
                ));
                if out.status.success() {
                    return;
                }
            }
            Err(e) => handoff_log(&format!("handoff: {prog} spawn error: {e}")),
        }
    }
    if let Some(loginctl) = find_executable("loginctl") {
        let session_id = std::env::var("XDG_SESSION_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let uid = peerparty_rt::os::linux::effective_user_id().to_string();
                let out = std::process::Command::new(&loginctl)
                    .args(["show-user", &uid, "-p", "Display", "--value"])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .ok()?;
                if !out.status.success() {
                    return None;
                }
                let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
                (!id.is_empty()).then_some(id)
            });
        if let Some(session_id) = session_id {
            handoff_log(&format!(
                "handoff: trying loginctl terminate-session {session_id}"
            ));
            match std::process::Command::new(&loginctl)
                .args(["terminate-session", &session_id])
                .stdin(std::process::Stdio::null())
                .output()
            {
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    handoff_log(&format!(
                        "handoff: loginctl terminate-session -> {} (stderr={:?})",
                        out.status,
                        stderr.trim()
                    ));
                }
                Err(e) => handoff_log(&format!("handoff: loginctl terminate-session error: {e}")),
            }
        }
    }
}

/// Executes the preferred SteamOS session switcher (`steamosctl` first, falling back to
/// `steamos-session-select`).
#[cfg(unix)]
pub(super) fn switch_session(to_desktop: bool) -> Result<(), HandoffError> {
    let steamosctl = find_executable("steamosctl");
    let session_select = find_executable("steamos-session-select");
    let cmds = session_switch_commands(steamosctl.is_some(), session_select.is_some(), to_desktop);
    if cmds.is_empty() {
        return Err(HandoffError::NoSessionSwitcher);
    }
    let mut last_err = String::new();
    for (prog, arg) in cmds {
        let Some(bin) = (if prog == "steamosctl" {
            steamosctl.as_ref()
        } else {
            session_select.as_ref()
        }) else {
            continue;
        };
        handoff_log(&format!("handoff: running {prog} {arg}"));
        match std::process::Command::new(bin)
            .arg(arg)
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                handoff_log(&format!(
                    "handoff: {prog} {arg} -> {} (stdout={:?}, stderr={:?})",
                    out.status,
                    stdout.trim(),
                    stderr.trim()
                ));
                return Ok(());
            }
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let err = String::from_utf8_lossy(&out.stderr);
                let detail = err.trim();
                last_err = if detail.is_empty() {
                    format!(
                        "{prog} {arg} exited with {} (stdout={:?})",
                        out.status,
                        stdout.trim()
                    )
                } else {
                    format!("{prog} {arg} exited with {}: {detail}", out.status)
                };
                handoff_log(&format!("handoff: {last_err}"));
            }
            Err(e) => {
                last_err = format!("{prog} {arg} failed: {e}");
                handoff_log(&format!("handoff: {last_err}"));
            }
        }
    }
    Err(HandoffError::SwitchFailed(last_err))
}
