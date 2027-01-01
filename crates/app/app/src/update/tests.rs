use super::*;

fn sample_bytes() -> &'static [u8] {
    if cfg!(target_os = "linux") {
        b"\x7fELF\x02"
    } else {
        b"MZexe"
    }
}

fn sample_ext() -> &'static str {
    if cfg!(target_os = "linux") {
        ".AppImage"
    } else {
        ".exe"
    }
}

#[test]
fn compares_versions_by_number_and_prerelease() {
    assert!(newer("0.1.10", "0.1.9"));
    assert!(newer("0.2.0", "0.1.99"));
    assert!(!newer("0.1.0", "0.1.0"));
    assert!(!newer("0.0.9", "0.1.0"));
    assert!(newer("1.6.0", "1.6.0-beta.2"));
    assert!(!newer("1.6.0-beta.2", "1.6.0"));
    assert!(newer("1.6.0-beta.2", "1.6.0-beta.1"));
    assert!(newer("1.6.0-beta.10", "1.6.0-beta.2"));
    assert!(newer("1.6.0-rc.1", "1.6.0-beta.9"));
    assert!(newer("1.6.0-beta.1", "1.5.9"));
}

fn answer_for(tag: &str, prerelease: bool, target_commitish: &str) -> serde_json::Value {
    let sum_name = CHECKSUM_FILES[0];
    serde_json::json!({
        "tag_name": tag,
        "name": format!("PeerParty {tag}"),
        "draft": false,
        "prerelease": prerelease,
        "target_commitish": target_commitish,
        "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
        "assets": [
            {"name": "THIRD-PARTY-NOTICES.md", "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/notices"), "size": 10},
            {"name": ASSET, "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/{ASSET}"), "size": 5, "digest": format!("sha256:{}", peerparty_core::hex(&release::sha256(sample_bytes())))},
            {"name": sum_name, "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/{sum_name}"), "size": 80}
        ]
    })
}

fn answer() -> serde_json::Value {
    answer_for("v0.2.0", false, "main")
}

#[test]
fn github_s_digest_makes_a_release_installable() {
    let (r, sums) = parse(&answer(), false).unwrap();
    assert_eq!(r.version, "0.2.0");
    assert_eq!(
        r.expected,
        Some(Expected {
            sha256: release::sha256(sample_bytes()),
            size: Some(5)
        })
    );
    assert!(r.installable());
    // With GitHub's digest the checksum file isn't needed.
    assert!(sums.is_none());
    // Downloads from anywhere but GitHub are refused.
    let mut v = answer();
    v["assets"][1]["browser_download_url"] = format!("https://example.com/{ASSET}").into();
    assert!(parse(&v, false).is_none());
    // Downloads from another GitHub repository are refused too.
    let mut other_repo = answer();
    other_repo["assets"][1]["browser_download_url"] =
        format!("https://github.com/{REPO}-fork/releases/download/v0.2.0/{ASSET}").into();
    assert!(parse(&other_repo, false).is_none());
    // An untrusted html_url falls back to this repository's releases page.
    let mut bad_page = answer();
    bad_page["html_url"] = "https://example.com/phish".into();
    let (r, _) = parse(&bad_page, false).unwrap();
    assert_eq!(r.page, releases_page());
}

#[test]
fn beta_channel_picks_highest_semver_and_skips_nightly_and_drafts() {
    let mut draft = answer_for("v9.9.9", false, "main");
    draft["draft"] = serde_json::json!(true);
    let list = serde_json::json!([
        answer_for("nightly", true, "deadbeef1234567"),
        draft,
        answer_for("v1.5.0", false, "main"),
        answer_for("v1.6.0-beta.2", true, "main"),
        answer_for("v1.6.0-beta.1", true, "main"),
    ]);
    let (r, _) = pick_beta(&list).unwrap();
    assert_eq!(r.version, "1.6.0-beta.2");
}

#[test]
fn nightly_channel_extracts_commit_and_detects_matching_build() {
    let rel = answer_for("nightly", true, "7f30131abcdef0123456789abcdef01234567890");
    let (r, _) = parse(&rel, true).unwrap();
    assert_eq!(r.version, "nightly (7f30131)");
    assert_eq!(
        r.commit.as_deref(),
        Some("7f30131abcdef0123456789abcdef01234567890")
    );
    assert!(!nightly_is_newer(
        r.commit.as_deref(),
        "7f30131abcdef0123456789abcdef01234567890",
        None
    ));
    assert!(!nightly_is_newer(r.commit.as_deref(), "7f30131", None));
    assert!(nightly_is_newer(r.commit.as_deref(), "8a783ca", None));
}

#[test]
fn without_a_digest_the_checksum_file_is_used_or_nothing_installs() {
    let mut v = answer();
    v["assets"][1].as_object_mut().unwrap().remove("digest");
    let (r, sums) = parse(&v, false).unwrap();
    assert!(!r.installable());
    assert_eq!(
        sums,
        Some((
            format!(
                "https://github.com/{REPO}/releases/download/v0.2.0/{}",
                CHECKSUM_FILES[0]
            ),
            Some(5)
        ))
    );
    // Neither: announced, not installable, and the reason is the window's own text.
    v["assets"].as_array_mut().unwrap().remove(2);
    let (r, sums) = parse(&v, false).unwrap();
    assert!(sums.is_none() && !r.installable() && r.why.is_none());
    let dir = std::env::temp_dir().join(format!("peerparty-update-none-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("peerparty{}", sample_ext()));
    std::fs::write(&f, sample_bytes()).unwrap();
    assert!(verify(&r, &f).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_download_must_match_the_release() {
    let dir = std::env::temp_dir().join(format!("peerparty-update-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join(format!("peerparty{}", sample_ext()));
    std::fs::write(&good, sample_bytes()).unwrap();
    let (mut r, _) = parse(&answer(), false).unwrap();
    assert!(verify(&r, &good).is_ok());
    let bad = dir.join(format!("peerparty (1){}", sample_ext()));
    let mut wrong = sample_bytes().to_vec();
    wrong[4] ^= 0xff;
    std::fs::write(&bad, &wrong).unwrap();
    assert!(verify(&r, &bad).is_err());
    // Wrong magic bytes, even with the right checksum.
    let text = dir.join(format!("peerparty (2){}", sample_ext()));
    std::fs::write(&text, b"hello").unwrap();
    r.expected = Some(Expected {
        sha256: release::sha256(b"hello"),
        size: Some(5),
    });
    assert!(verify(&r, &text).is_err());
    // The right checksum but another size.
    r.expected = Some(Expected {
        sha256: release::sha256(sample_bytes()),
        size: Some(6),
    });
    assert!(verify(&r, &good).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unsupported_platform_announces_without_installing() {
    let (r, _) = parse(&answer(), false).unwrap();
    assert!(r.installable());
    assert_eq!(for_platform(r.clone(), true), r);
    let other = for_platform(r.clone(), false);
    assert!(!other.installable());
    assert_eq!(
        (other.version.as_str(), other.page.as_str()),
        ("0.2.0", r.page.as_str())
    );
    assert_eq!(other.why.as_deref(), Some(t!("update.err_platform")));
    let dir =
        std::env::temp_dir().join(format!("peerparty-update-platform-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("peerparty{}", sample_ext()));
    std::fs::write(&f, sample_bytes()).unwrap();
    assert_eq!(
        verify(&other, &f),
        Err(UpdateError(t!("update.err_platform").to_string()))
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(INSTALLS_HERE, cfg!(any(windows, target_os = "linux")));
}

#[test]
fn the_old_exe_sits_beside_the_new_one() {
    assert_eq!(
        old_path(Path::new(r"C:\x\peerparty.exe")),
        Path::new(r"C:\x\peerparty.exe.old")
    );
}

#[test]
fn formats_stable_and_nightly_current_versions() {
    assert_eq!(
        format_current_version("", "5986f04abcdef", "1.5.4"),
        "1.5.4"
    );
    assert_eq!(
        format_current_version_tag("", "5986f04abcdef", "1.5.4"),
        "v1.5.4"
    );
    assert_eq!(
        format_current_version("nightly", "5986f04abcdef", "1.5.4"),
        "nightly (5986f04)"
    );
    assert_eq!(
        format_current_version_tag("nightly", "5986f04abcdef", "1.5.4"),
        "nightly (5986f04)"
    );
    assert_eq!(format_current_version("nightly", "", "1.5.4"), "nightly");
    assert_eq!(
        format_current_version_tag("nightly", "", "1.5.4"),
        "nightly"
    );
}

#[test]
fn parses_pid_from_staging_tmp_filename() {
    assert_eq!(staging_pid("peerparty-update-1234-5.tmp"), Some(1234));
    assert_eq!(staging_pid("peerparty-update-42-0.tmp"), Some(42));
    assert_eq!(staging_pid("peerparty-update-0-1.tmp"), None);
    assert_eq!(staging_pid("peerparty-update-1234.tmp"), None);
    assert_eq!(staging_pid("peerparty-update-abc-1.tmp"), None);
    assert_eq!(staging_pid("peerparty-update-1234-abc.tmp"), None);
    assert_eq!(staging_pid("peerparty-update-1234-.tmp"), None);
    assert_eq!(staging_pid("other-1234-1.tmp"), None);
}

#[test]
fn clean_up_staging_preserves_live_and_recent_files() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-update-cleanup-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let live = dir.join("peerparty-update-1001-1.tmp");
    let dead = dir.join("peerparty-update-1002-1.tmp");
    let ambiguous = dir.join("peerparty-update-legacy.tmp");
    let unrelated = dir.join("keep-me.tmp");
    for f in [&live, &dead, &ambiguous, &unrelated] {
        std::fs::write(f, b"tmp").unwrap();
    }

    let now = std::time::SystemTime::now();
    clean_up_staging_in(&dir, now, |pid| pid == 1001);
    assert!(live.exists(), "live instance staging file must be kept");
    assert!(!dead.exists(), "dead instance staging file must be removed");
    assert!(
        ambiguous.exists(),
        "recent unparsable staging file must be kept"
    );
    assert!(unrelated.exists(), "unrelated file must be kept");

    // Once past the grace window, unparsable staging files are swept.
    let later = now + Duration::from_secs(60 * 60 + 10);
    clean_up_staging_in(&dir, later, |pid| pid == 1001);
    assert!(
        live.exists(),
        "live instance staging file must still be kept"
    );
    assert!(
        !ambiguous.exists(),
        "stale unparsable staging file must be removed"
    );
    assert!(unrelated.exists(), "unrelated file must still be kept");

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_swap_in_remove_old_only_ignores_not_found() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-update-remove-old-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let missing = dir.join("missing.old");
    assert!(remove_old_file(&missing).is_ok());

    let existing = dir.join("existing.old");
    std::fs::write(&existing, b"old").unwrap();
    assert!(remove_old_file(&existing).is_ok());
    assert!(!existing.exists());

    // A directory cannot be removed via remove_file (returns EISDIR/EPERM, not NotFound).
    let subdir = dir.join("dir.old");
    std::fs::create_dir(&subdir).unwrap();
    let err = remove_old_file(&subdir).unwrap_err();
    assert_ne!(err.kind(), std::io::ErrorKind::NotFound);

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_swap_in_backup_copy_rejects_preexisting_symlink() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-update-backup-symlink-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let target = dir.join("peerparty");
    std::fs::write(&target, b"new-content").unwrap();

    let old = dir.join("peerparty.old");
    assert!(copy_target_no_follow(&target, &old).is_ok());
    assert_eq!(std::fs::read(&old).unwrap(), b"new-content");
    let _ = std::fs::remove_file(&old);

    let victim = dir.join("victim");
    std::fs::write(&victim, b"untouched").unwrap();
    std::os::unix::fs::symlink(&victim, &old).unwrap();

    let err = copy_target_no_follow(&target, &old).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");

    let _ = std::fs::remove_dir_all(&dir);
}

static TEST_STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct StateGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: Option<Status>,
}

impl StateGuard {
    fn lock() -> Self {
        let lock = TEST_STATE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = state().lock().clone();
        Self { _lock: lock, prev }
    }
}

impl Drop for StateGuard {
    fn drop(&mut self) {
        *state().lock() = self.prev.take();
    }
}

#[test]
fn reset_preserves_restarting_and_install_requires_ready() {
    let _guard = StateGuard::lock();
    *state().lock() = Some(Status::Restarting);
    reset();
    assert!(
        matches!(status(), Some(Status::Restarting)),
        "reset() must not clear Status::Restarting"
    );

    let Some((r, _)) = parse(&answer(), false) else {
        panic!("sample release must parse");
    };
    assert!(
        !install(r.clone(), std::path::PathBuf::from("unused")),
        "install() must refuse when status is Restarting"
    );
    *state().lock() = Some(Status::Available(r.clone()));
    assert!(
        !install(r, std::path::PathBuf::from("unused")),
        "install() must refuse when status is Available"
    );
}

#[test]
fn stale_check_cannot_overwrite_download_ready_or_restarting() {
    let _guard = StateGuard::lock();
    let Some((r, _)) = parse(&answer(), false) else {
        panic!("sample release must parse");
    };
    let active_gen = CHECK_GEN.load(AtomicOrdering::SeqCst);

    let cases = [
        Status::Downloading(r.clone(), 1, Some(5)),
        Status::Ready(r, std::path::PathBuf::from("peerparty-update-test.tmp")),
        Status::Restarting,
    ];
    for expected in cases {
        *state().lock() = Some(expected.clone());
        assert!(
            !set_if_check_active(active_gen, Status::UpToDate),
            "stale check must not overwrite {expected:?}"
        );
        assert_eq!(status(), Some(expected));
    }
}
