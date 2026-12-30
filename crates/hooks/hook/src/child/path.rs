use crate::log;
use crate::sys::win::wide;

/// A folder as the comparisons here want it: lower case, backslashes, a trailing one,
/// no `\\?\` prefix.
pub(super) fn norm_dir(s: &str) -> Option<String> {
    let mut s = norm_path(s);
    if s.is_empty() {
        return None;
    }
    if !s.ends_with('\\') {
        s.push('\\');
    }
    Some(s)
}

pub(super) fn norm_path(s: &str) -> String {
    let s = s
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_ascii_lowercase();
    let s = if let Some(rest) = s.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else {
        s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
    };
    let (prefix, rest) = if let Some(after) = s.strip_prefix(r"\\") {
        let mut parts = after.split('\\').filter(|c| !c.is_empty());
        match (parts.next(), parts.next()) {
            (Some(srv), Some(share)) => {
                let tail: Vec<&str> = parts.collect();
                (format!(r"\\{srv}\{share}"), tail)
            }
            _ => return s,
        }
    } else if s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
        (
            s[..2].to_string(),
            s[2..].split('\\').filter(|c| !c.is_empty()).collect(),
        )
    } else {
        (
            String::new(),
            s.split('\\').filter(|c| !c.is_empty()).collect(),
        )
    };
    let rooted = !prefix.is_empty() || s.starts_with('\\');
    let mut stack: Vec<&str> = Vec::with_capacity(rest.len());
    for comp in rest {
        match comp {
            "." => {}
            ".." => {
                if stack.last().is_some_and(|&last| last != "..") {
                    stack.pop();
                } else if !rooted {
                    stack.push("..");
                }
            }
            c => stack.push(c),
        }
    }
    if prefix.is_empty() {
        if rooted {
            format!(r"\{}", stack.join(r"\"))
        } else {
            stack.join(r"\")
        }
    } else if stack.is_empty() {
        format!(r"{prefix}\")
    } else {
        format!(r"{prefix}\{}", stack.join(r"\"))
    }
}

/// Detects the install folder, lower case with a trailing backslash, when this process is
/// Unreal's starter (see `is_unreal_starter_dir`).
pub(super) fn detect_unreal_root() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if !is_unreal_starter_dir(dir) {
        return None;
    }
    let s = norm_dir(&dir.to_string_lossy())?;
    log!(
        "child: {} is Unreal's starter; the game it starts gets peerparty",
        exe.display()
    );
    Some(s)
}

/// Whether `dir` is an Unreal game's install folder holding its starter: an `Engine`
/// folder beside a `<Project>\Binaries\<Platform>\` folder with a `*-Shipping.exe` in
/// it. The game itself lives in that Binaries folder, so it never matches this.
pub(super) fn is_unreal_starter_dir(dir: &std::path::Path) -> bool {
    if !dir.join("Engine").is_dir() {
        return false;
    }
    let Ok(projects) = std::fs::read_dir(dir) else {
        return false;
    };
    projects
        .flatten()
        .filter(|p| p.path().is_dir())
        .any(|project| {
            let Ok(platforms) = std::fs::read_dir(project.path().join("Binaries")) else {
                return false;
            };
            platforms.flatten().any(|platform| {
                let Ok(files) = std::fs::read_dir(platform.path()) else {
                    return false;
                };
                files.flatten().any(|f| {
                    f.file_name()
                        .to_string_lossy()
                        .as_bytes()
                        .last_chunk::<13>()
                        .is_some_and(|s| s.eq_ignore_ascii_case(b"-shipping.exe"))
                })
            })
        })
}

/// Detects where this process's package is installed, lower case with a trailing backslash.
pub(super) fn detect_package_roots() -> Vec<String> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    if crate::sys::wine::is_wine() {
        return Vec::new();
    }
    let k32 = crate::sys::win::wide("kernel32.dll");
    // SAFETY: `k32` and the procedure name are NUL-terminated; `GetModuleHandleW` returns a valid module or null (which `GetProcAddress` rejects).
    let Some(f) = (unsafe {
        GetProcAddress(
            GetModuleHandleW(k32.as_ptr()),
            c"GetCurrentPackagePath".as_ptr().cast(),
        )
    }) else {
        return Vec::new();
    };
    // SAFETY: `GetCurrentPackagePath` has the `extern "system" fn(*mut u32, *mut u16) -> i32` signature.
    let get: unsafe extern "system" fn(*mut u32, *mut u16) -> i32 =
        unsafe { std::mem::transmute(f) };
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `len` points to `buf`'s capacity in UTF-16 units and `buf` is writable.
    if unsafe { get(&mut len, buf.as_mut_ptr()) } != 0 {
        return Vec::new();
    }
    let used = (len as usize).saturating_sub(1).min(buf.len());
    let Some(pkg) = norm_dir(&String::from_utf16_lossy(&buf[..used])) else {
        return Vec::new();
    };
    let mut roots = vec![pkg];
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(|d| norm_dir(&d.to_string_lossy())))
        && !roots.iter().any(|r| dir.starts_with(r.as_str()))
    {
        roots.push(dir);
    }
    roots
}

/// A NUL-terminated UTF-16 string of any length up to 32K units (command lines are
/// often longer than read::wstr allows).
pub(super) fn long_wstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    // SAFETY: Caller supplies a NUL-terminated UTF-16 string pointer (or null, checked above).
    while n < 32768 && unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: We scanned `n` initialized UTF-16 units before the NUL terminator (or 32,768 cap).
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// The program a CreateProcess call starts: its application name, or what Windows reads
/// from its command line (`program_of`), in `dir` when relative.
pub(super) fn image_of(app: *const u16, cmd: *const u16, dir: *const u16) -> String {
    let a = long_wstr(app);
    if !a.is_empty() {
        return full_image(&a, dir);
    }
    program_of(&long_wstr(cmd), &|candidate: &str| {
        let full = full_image(candidate, dir);
        let p = std::path::Path::new(&full);
        p.is_file() || (p.extension().is_none() && p.with_extension("exe").is_file())
    })
    .map(|p| full_image(&p, dir))
    .unwrap_or_default()
}

/// The program a command line starts, as CreateProcess reads one without an application
/// name: a quoted first word as it is; unquoted, the shortest run of its first words
/// (split at spaces and tabs) that names a file (`exists`), so `C:\Program Files\Game\
/// game.exe -x` is the game, not `C:\Program`. Else the first word. `.exe` is added
/// to a name without an extension, as Windows does.
pub(super) fn program_of(line: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let line = line.trim_start_matches([' ', '\t']);
    if let Some(rest) = line.strip_prefix('"') {
        let p = rest.split('"').next().unwrap_or("");
        return (!p.is_empty()).then(|| with_exe(p));
    }
    let mut first = None;
    for (i, c) in line
        .char_indices()
        .chain(std::iter::once((line.len(), ' ')))
    {
        if c == ' ' || c == '\t' {
            let candidate = &line[..i];
            if candidate.is_empty() {
                continue;
            }
            first.get_or_insert(candidate);
            if exists(candidate) {
                return Some(with_exe(candidate));
            }
        }
    }
    first.map(with_exe)
}

fn with_exe(p: &str) -> String {
    if std::path::Path::new(p).extension().is_none() {
        format!("{p}.exe")
    } else {
        p.to_string()
    }
}

/// Expands Windows 8.3 short path components (`~1`) via `GetLongPathNameW` without
/// opening file handles through `CreateFileW` (which could re-enter save file hooks).
pub(super) fn long_path_name(s: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let src = wide(s);
    // SAFETY: `src` is NUL-terminated UTF-16; passing null and length 0 queries the required buffer size.
    let need = unsafe { GetLongPathNameW(src.as_ptr(), std::ptr::null_mut(), 0) } as usize;
    if need == 0 || need > 32768 {
        return None;
    }
    let mut buf = vec![0u16; need];
    // SAFETY: `src` is NUL-terminated UTF-16 and `buf` holds `buf.len()` writable UTF-16 units.
    let got =
        unsafe { GetLongPathNameW(src.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if got == 0 || got >= buf.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..got]))
}

/// Normalizes a candidate temp folder and rejects paths too broad to treat as temp
/// (relative paths, drive/UNC roots, `%WINDIR%`/`%SystemRoot%`, or bare `%USERPROFILE%`,
/// which `GetTempPathW` falls back to when `TEMP`/`TMP` are unset).
pub(super) fn safe_temp_dir(
    path: &str,
    windir: Option<&str>,
    userprofile: Option<&str>,
) -> Option<String> {
    let dir = norm_dir(path)?;
    let is_deep_drive = dir.len() > 3
        && dir.as_bytes()[0].is_ascii_alphabetic()
        && dir.as_bytes()[1] == b':'
        && dir.as_bytes()[2] == b'\\';
    let is_deep_unc = dir
        .strip_prefix(r"\\")
        .is_some_and(|rest| rest.split('\\').filter(|c| !c.is_empty()).count() >= 3);
    if !is_deep_drive && !is_deep_unc {
        return None;
    }
    if windir.and_then(norm_dir).is_some_and(|w| dir == w) {
        return None;
    }
    if userprofile.and_then(norm_dir).is_some_and(|u| dir == u) {
        return None;
    }
    Some(dir)
}

/// Detects the user's temp folder(s), lower case with a trailing backslash.
pub(super) fn detect_temp_roots() -> Vec<String> {
    let windir = std::env::var("SystemRoot")
        .or_else(|_| std::env::var("WINDIR"))
        .ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    let mut out = Vec::new();
    let mut push = |raw: String| {
        if let Some(d) = safe_temp_dir(&raw, windir.as_deref(), userprofile.as_deref())
            && !out.contains(&d)
        {
            out.push(d);
        }
        if let Some(long) = long_path_name(&raw)
            && let Some(d) = safe_temp_dir(&long, windir.as_deref(), userprofile.as_deref())
            && !out.contains(&d)
        {
            out.push(d);
        }
    };
    push(std::env::temp_dir().to_string_lossy().into_owned());
    for var in ["TEMP", "TMP"] {
        if let Ok(v) = std::env::var(var) {
            push(v);
        }
    }
    out
}

/// PeerParty's own program (the launcher's `PEERPARTY_EXE`, or any `peerparty.exe`): its
/// `--attach` helper, started from here for a child of the other bitness, mustn't be
/// followed in turn. `path` and `exe` are `norm_path`'s.
pub(super) fn is_peerparty(path: &str, exe: Option<&str>) -> bool {
    exe.is_some_and(|e| e == path) || path.rsplit('\\').next() == Some("peerparty.exe")
}

/// The program a CreateProcess call starts, as a full path where it can be: a relative
/// one is the starting folder's (or ours).
fn full_image(image: &str, dir: *const u16) -> String {
    let p = std::path::Path::new(image.trim_matches('"'));
    if p.is_absolute() || image.starts_with(r"\\") {
        return image.to_string();
    }
    // Where CreateProcess looks for a relative name: this program's folder, then the
    // current folder (the child's `dir` isn't searched, but is the best guess left).
    let bases: Vec<std::path::PathBuf> = [
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.to_path_buf())),
        std::env::current_dir().ok(),
        Some(long_wstr(dir))
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from),
    ]
    .into_iter()
    .flatten()
    .collect();
    let found = bases
        .iter()
        .map(|b| b.join(p))
        .find(|f| f.is_file() || (f.extension().is_none() && f.with_extension("exe").is_file()));
    match found.or_else(|| bases.last().map(|b| b.join(p))) {
        Some(f) => f.to_string_lossy().into_owned(),
        None => image.to_string(),
    }
}
