//! [`AppBackend`] implementation bridging `peerparty_shell_ui` to the
//! `app` binary crate (`scan`, `saves`, `update`, `log_upload`, `steamos`, `platform`,
//! `rfd`, `launch`, and Linux Gamescope/DRM/PipeWire helpers).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use eframe::egui;
use peerparty_shell_ui::backend::{
    AppBackend, BackendError, CompatInfo, GameEntry, GameSource, LaunchArgsRequest,
    LogUploadStatus, RgbaImageData, RoomCodeInfo, SaveBackupInfo, SaveOpError, SavePlayerInfo,
    SaveSourceKind, ScanEvent, SteamIdLook, SteamosInstallReport, UpdateChannel, UpdatePreview,
    UpdateRelease, UpdateStatus,
};
use peerparty_sys::diagnostics::RunDiagnosis;

#[derive(Default)]
pub struct AppBackendImpl {
    last_release: Mutex<Option<crate::update::Release>>,
}

pub(crate) fn backend() -> Arc<dyn AppBackend> {
    static INSTANCE: OnceLock<Arc<dyn AppBackend>> = OnceLock::new();
    Arc::clone(INSTANCE.get_or_init(|| Arc::new(AppBackendImpl::default())))
}

fn map_source(s: peerparty_scan::scan::Source) -> GameSource {
    use peerparty_scan::scan::Source;
    match s {
        Source::Steam => GameSource::Steam,
        Source::Epic => GameSource::Epic,
        Source::Gog => GameSource::Gog,
        Source::Xbox => GameSource::Xbox,
        Source::Folder => GameSource::Folder,
        Source::Added => GameSource::Added,
    }
}

fn unmap_source(s: GameSource) -> peerparty_scan::scan::Source {
    use peerparty_scan::scan::Source;
    match s {
        GameSource::Steam => Source::Steam,
        GameSource::Epic => Source::Epic,
        GameSource::Gog => Source::Gog,
        GameSource::Xbox => Source::Xbox,
        GameSource::Folder => Source::Folder,
        GameSource::Added => Source::Added,
    }
}

fn map_save_kind(k: peerparty_scan::saves::SourceKind) -> SaveSourceKind {
    use peerparty_scan::saves::SourceKind;
    match k {
        SourceKind::Files => SaveSourceKind::Files,
        SourceKind::Prefs => SaveSourceKind::Prefs,
        SourceKind::Steam => SaveSourceKind::Steam,
        SourceKind::Eos => SaveSourceKind::Eos,
        SourceKind::Galaxy => SaveSourceKind::Galaxy,
        SourceKind::PlayFab => SaveSourceKind::PlayFab,
        SourceKind::Ugs => SaveSourceKind::Ugs,
    }
}

fn map_save_err(e: peerparty_scan::saves::SaveError) -> SaveOpError {
    use peerparty_scan::saves::SaveError;
    match e {
        SaveError::Running(p) => SaveOpError::Running(p),
        SaveError::Same => SaveOpError::Same,
        SaveError::BadPlayer(p) => SaveOpError::BadPlayer(p),
        SaveError::TooBig { what, mb } => SaveOpError::TooBig { what, mb },
        SaveError::NoBackup(name) => SaveOpError::NoBackup(name),
        SaveError::Io(s) => SaveOpError::Io(s),
    }
}

fn game_saves_for(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
) -> peerparty_scan::saves::GameSaves {
    let listed = std::path::absolute(exe).unwrap_or_else(|_| exe.to_path_buf());
    let k = if key.is_empty() {
        peerparty_rt::store::key_of(&listed)
    } else {
        key.to_string()
    };
    peerparty_scan::saves::GameSaves::for_game(&k, Some(exe), game_dir)
}

impl AppBackendImpl {
    fn map_release(&self, r: &crate::update::Release) -> UpdateRelease {
        *self.last_release.lock().unwrap_or_else(|e| e.into_inner()) = Some(r.clone());
        UpdateRelease {
            version: r.version.clone(),
            tag: if r.version.starts_with("nightly") {
                r.version.clone()
            } else {
                format!("v{}", r.version)
            },
            url: r.page.clone(),
            notes: r.why.clone().unwrap_or_default(),
            asset_url: None,
            asset_name: None,
            asset_size: None,
            sha256: None,
            prerelease: r.version.contains('-'),
            installable: r.installable(),
        }
    }

    fn resolve_release(&self, release: &UpdateRelease) -> Option<crate::update::Release> {
        let guard = self.last_release.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|r| r.version == release.version)
            .cloned()
            .or_else(|| {
                if let Some(crate::update::Status::Available(r))
                | Some(crate::update::Status::Downloading(r, ..))
                | Some(crate::update::Status::Ready(r, _)) = crate::update::status()
                    && r.version == release.version
                {
                    return Some(r);
                }
                None
            })
    }
}

impl AppBackend for AppBackendImpl {
    fn version_tag(&self) -> String {
        crate::update::current_version_tag()
    }

    fn current_version(&self) -> String {
        crate::update::current_version()
    }

    fn install_image_loaders(&self, ctx: &egui::Context) {
        crate::ui::covers::install(ctx);
    }

    fn user_name(&self) -> String {
        crate::platform::user_name()
    }

    fn logs_dir(&self) -> PathBuf {
        crate::platform::logs_dir()
    }

    fn data_dir(&self) -> PathBuf {
        crate::platform::data_dir()
    }

    fn open_url(&self, url: &str) {
        crate::platform::open_url(url);
    }

    fn reveal(&self, path: &Path) {
        crate::platform::reveal(path);
    }

    fn in_front(&self) -> bool {
        crate::platform::in_front()
    }

    fn set_background(&self, back: bool) {
        crate::platform::background(back);
    }

    fn close_game(&self, pid: u32) -> bool {
        crate::platform::close_game(pid)
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).pick_folder()
    }

    fn pick_exe(&self, dir: Option<&Path>, title: &str) -> Option<PathBuf> {
        let (label, exts): (&str, &[&str]) = if cfg!(windows) {
            ("Programs & scripts", &["exe", "bat", "cmd"])
        } else {
            ("Programs", &["exe"])
        };
        let mut dlg = rfd::FileDialog::new()
            .set_title(title)
            .add_filter(label, exts);
        if let Some(d) = dir {
            dlg = dlg.set_directory(d);
        }
        dlg.pick_file()
    }

    fn pick_save_bat(&self, dir: &Path, default_name: &str, title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(title)
            .set_directory(dir)
            .set_file_name(default_name)
            .add_filter("Batch file", &["bat"])
            .save_file()
    }

    fn pick_save_backup_dir(&self, title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).pick_folder()
    }

    fn scan_library(
        &self,
        folders: &[PathBuf],
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Receiver<ScanEvent> {
        let (tx, rx) = channel();
        let folders = folders.to_vec();
        std::thread::spawn(move || {
            let (inner_tx, inner_rx) = channel();
            let forward = std::thread::spawn(move || {
                for f in inner_rx {
                    let done = matches!(f, peerparty_scan::scan::Found::Done);
                    let ev = match f {
                        peerparty_scan::scan::Found::Game(g) => ScanEvent::Game(GameEntry {
                            name: g.name,
                            exe: g.exe,
                            dir: g.dir,
                            source: map_source(g.source),
                            cover: g.cover,
                            art: g.art,
                        }),
                        peerparty_scan::scan::Found::Done => ScanEvent::Done,
                    };
                    if tx.send(ev).is_err() {
                        return;
                    }
                    wake();
                    if done {
                        return;
                    }
                }
            });
            peerparty_scan::scan::scan(folders, inner_tx);
            let _ = forward.join();
        });
        rx
    }

    fn inspect_compat(&self, exe: &Path, dir: &Path) -> CompatInfo {
        peerparty_scan::compat::inspect(exe, dir)
    }

    fn find_game_root(&self, exe: &Path, folders: &[PathBuf]) -> Option<(PathBuf, bool)> {
        peerparty_sys::gameroot::find(exe, folders).map(|(p, _)| (p, true))
    }

    fn list_programs(&self, dir: &Path) -> Vec<PathBuf> {
        peerparty_scan::mainexe::programs(dir)
    }

    fn root_programs(&self, root: &Path) -> Vec<PathBuf> {
        peerparty_scan::mainexe::root_programs(root)
    }

    fn steam_id_check(&self, exe: &Path, dir: &Path) -> (SteamIdLook, bool) {
        if peerparty_scan::steamid::quick_app_id(exe).is_some() {
            return (SteamIdLook::default(), false);
        }
        let look = peerparty_scan::steamid::Game::look(exe, Some(dir));
        let missing = look.missing(exe);
        (
            SteamIdLook {
                uses_steam: look.uses_steam,
                programs: look.programs,
            },
            missing,
        )
    }

    fn steam_id_missing(&self, look: &SteamIdLook, exe: &Path) -> bool {
        if !look.uses_steam {
            return false;
        }
        peerparty_scan::steamid::Game {
            uses_steam: look.uses_steam,
            programs: look.programs.clone(),
        }
        .missing(exe)
    }

    fn load_image_thumbnail(&self, path: &Path, size: u32) -> Option<RgbaImageData> {
        image::open(path).ok().map(|img| {
            let img = img.thumbnail(size, size).to_rgba8();
            RgbaImageData {
                w: img.width(),
                h: img.height(),
                rgba: img.into_raw(),
            }
        })
    }

    fn load_icon_rgba(&self, exe: &Path, png: Option<&Path>, size: usize) -> Option<RgbaImageData> {
        if let Some(img) = png.and_then(|p| self.load_image_thumbnail(p, size as u32)) {
            return Some(img);
        }
        crate::platform::exe_icon(exe, i32::try_from(size).unwrap_or(64)).map(|r| RgbaImageData {
            rgba: r.pixels,
            w: r.width as u32,
            h: r.height as u32,
        })
    }

    fn inspect_saves(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
    ) -> (Vec<SavePlayerInfo>, bool) {
        let saves = game_saves_for(key, exe, game_dir);
        let known = !saves.discovered().is_empty();
        let list = saves
            .inspect()
            .into_iter()
            .map(|p| SavePlayerInfo {
                slot: p.slot,
                files: p.files,
                bytes: p.bytes,
                newest: p.newest,
                kinds: p.kinds.into_iter().map(map_save_kind).collect(),
                backups: p
                    .backups
                    .into_iter()
                    .map(|b| SaveBackupInfo {
                        label: b.id.clone(),
                        id: b.id,
                        created: b.when.unwrap_or(SystemTime::UNIX_EPOCH),
                        size: 0,
                    })
                    .collect(),
                folder: p.folder,
                running: p.running,
            })
            .collect();
        (list, known)
    }

    fn has_later_player_saves(&self, key: &str) -> bool {
        peerparty_scan::saves::GameSaves::has_later_players(key)
    }

    fn copy_save(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        from: u32,
        to: u32,
    ) -> Result<usize, SaveOpError> {
        game_saves_for(key, exe, game_dir)
            .copy(from, to)
            .map(|r| r.files)
            .map_err(map_save_err)
    }

    fn swap_saves(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        a: u32,
        b: u32,
    ) -> Result<(), SaveOpError> {
        game_saves_for(key, exe, game_dir)
            .swap(a, b)
            .map(|_| ())
            .map_err(map_save_err)
    }

    fn reset_save(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        slot: u32,
    ) -> Result<(), SaveOpError> {
        game_saves_for(key, exe, game_dir)
            .reset(slot)
            .map(|_| ())
            .map_err(map_save_err)
    }

    fn restore_save(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        slot: u32,
        id: &str,
    ) -> Result<(), SaveOpError> {
        game_saves_for(key, exe, game_dir)
            .restore(slot, id)
            .map(|_| ())
            .map_err(map_save_err)
    }

    fn clean_save_backups(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        slot: u32,
    ) -> usize {
        game_saves_for(key, exe, game_dir).clean_backups(slot)
    }

    fn add_save_folder(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        dir: &Path,
    ) -> Result<(), SaveOpError> {
        game_saves_for(key, exe, game_dir)
            .add_discovered_folder(dir)
            .map_err(map_save_err)
    }

    fn build_launch_args(&self, req: LaunchArgsRequest<'_>) -> Vec<String> {
        let _ = req;
        Vec::new()
    }

    fn crt_quote(&self, arg: &str) -> String {
        crate::crt_quote(arg)
    }

    fn spawn_session(
        &self,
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

    fn signal_invite(&self, accept: bool) -> bool {
        crate::signal_invite(accept).unwrap_or(false)
    }

    fn update_status(&self) -> Option<UpdateStatus> {
        crate::update::status().map(|s| match s {
            crate::update::Status::Checking => UpdateStatus::Checking,
            crate::update::Status::UpToDate => UpdateStatus::UpToDate,
            crate::update::Status::Available(r) => UpdateStatus::Available(self.map_release(&r)),
            crate::update::Status::Downloading(r, got, total) => {
                UpdateStatus::Downloading(self.map_release(&r), got, total)
            }
            crate::update::Status::Ready(r, path) => {
                UpdateStatus::Ready(self.map_release(&r), path)
            }
            crate::update::Status::Restarting => UpdateStatus::Restarting,
            crate::update::Status::Failed(why) => UpdateStatus::Failed(why),
        })
    }

    fn update_available(&self) -> Option<UpdateRelease> {
        crate::update::available().map(|r| self.map_release(&r))
    }

    fn update_busy(&self) -> bool {
        crate::update::busy()
    }

    fn update_in_addon(&self) -> bool {
        crate::update::in_addon()
    }

    fn update_now_secs(&self) -> u64 {
        crate::update::now_secs()
    }

    fn update_every_secs(&self) -> u64 {
        crate::update::EVERY.as_secs()
    }

    fn update_preview(&self) -> Option<UpdatePreview> {
        None
    }

    fn update_check(&self, channel: UpdateChannel, wake: Box<dyn Fn() + Send + Sync>) {
        crate::update::check_in_background(channel, wake);
    }

    fn update_download(&self, release: &UpdateRelease, wake: Box<dyn Fn() + Send + Sync>) {
        if let Some(r) = self.resolve_release(release) {
            crate::update::download(r, wake);
        }
    }

    fn update_install(&self, release: &UpdateRelease, path: &Path) -> bool {
        let Some(r) = self.resolve_release(release) else {
            return false;
        };
        crate::update::install(r, path.to_path_buf())
    }

    fn update_cancel(&self) {
        crate::update::cancel();
    }

    fn update_reset(&self) {
        crate::update::reset();
    }

    fn log_upload_status(&self) -> Option<LogUploadStatus> {
        crate::log_upload::status().map(|s| match s {
            crate::log_upload::Status::RequestingCode => LogUploadStatus::RequestingCode,
            crate::log_upload::Status::AwaitingAuth {
                user_code,
                verification_uri,
            } => LogUploadStatus::AwaitingAuth {
                user_code,
                verification_uri,
            },
            crate::log_upload::Status::Uploading { file_count } => {
                LogUploadStatus::Uploading { file_count }
            }
            crate::log_upload::Status::Done {
                gist_url,
                issue_url,
                file_count,
            } => LogUploadStatus::Done {
                gist_url,
                issue_url,
                file_count,
            },
            crate::log_upload::Status::Failed(e) => LogUploadStatus::Failed(e),
        })
    }

    fn log_upload_has_saved_token(&self) -> bool {
        crate::log_upload::has_saved_token()
    }

    fn log_upload_recent_count(&self) -> usize {
        crate::log_upload::recent_log_count()
    }

    fn start_log_upload(&self, wake: Box<dyn Fn() + Send + Sync>) {
        crate::log_upload::start_in_background(wake);
    }

    fn cancel_log_upload(&self) {
        crate::log_upload::cancel();
    }

    fn sign_out_log_upload(&self) {
        crate::log_upload::forget_saved_token();
    }

    fn analyze_run_logs(
        &self,
        req: peerparty_shell_ui::backend::RunLogAnalysisRequest<'_>,
    ) -> Option<RunDiagnosis> {
        let peerparty_shell_ui::backend::RunLogAnalysisRequest {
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

    fn steamos_is_steamos(&self) -> bool {
        peerparty_steamos::is_steamos()
    }

    fn steamos_is_registered(&self) -> bool {
        peerparty_steamos::is_registered()
    }

    fn steamos_build_id(&self) -> String {
        peerparty_steamos::current_build_id()
    }

    fn steamos_prompt_should_show(
        &self,
        on_steamos: bool,
        registered: bool,
        dismissed: bool,
        dismissed_ver: Option<&str>,
    ) -> bool {
        let is_dismissed = peerparty_steamos::is_prompt_dismissed(
            dismissed,
            dismissed_ver,
            &peerparty_steamos::current_build_id(),
        );
        peerparty_steamos::prompt_decision(on_steamos, registered, is_dismissed)
            == peerparty_steamos::PromptDecision::Show
    }

    fn steamos_install_self(&self) -> Result<SteamosInstallReport, BackendError> {
        peerparty_steamos::install_self()
            .map(|r| SteamosInstallReport {
                registered: true,
                profiles_updated: r.profiles_updated,
                summary: r.install_dir.display().to_string(),
            })
            .map_err(|e| BackendError::Steamos(e.to_string()))
    }

    fn steamos_sync_if_needed(&self) -> Option<Result<String, BackendError>> {
        peerparty_steamos::sync_installed_self_if_needed()
            .map(|r| r.map_err(|e| BackendError::Steamos(e.to_string())))
    }

    fn steamos_should_open_osk(&self, typing: bool, pad_mode: bool) -> bool {
        peerparty_rt::steamos::should_open_steam_keyboard(
            pad_mode,
            self.linux_in_gamescope(),
            peerparty_steamos::is_steamos(),
            typing,
        )
    }

    fn linux_in_gamescope(&self) -> bool {
        #[cfg(unix)]
        {
            crate::backend::linux::display::in_gamescope()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    fn linux_suspend_secs(&self) -> u64 {
        #[cfg(unix)]
        {
            peerparty_input::linux_pads::suspend_secs()
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    fn linux_connected_drm_count(&self) -> usize {
        #[cfg(unix)]
        {
            crate::backend::linux::display::connected_drm_count()
        }
        #[cfg(not(unix))]
        {
            1
        }
    }

    fn linux_connected_drm_displays(&self) -> Vec<peerparty_rt::display::MonitorInfo> {
        #[cfg(unix)]
        {
            let drm = crate::backend::linux::display::connected_drm_displays();
            let mut x = 0i32;
            drm.into_iter()
                .enumerate()
                .map(|(i, d)| {
                    let label = d.display_label();
                    let b = peerparty_host::MonitorBounds {
                        x,
                        y: 0,
                        width: d.width,
                        height: d.height,
                        dpi: 96,
                    };
                    x = x.saturating_add(d.width as i32);
                    peerparty_host::MonitorInfo {
                        bounds: b,
                        name: label,
                        refresh_hz: d.refresh_hz,
                        primary: i == 0,
                    }
                })
                .collect()
        }
        #[cfg(not(unix))]
        {
            Vec::new()
        }
    }

    fn linux_audio_sinks(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    fn linux_can_handoff_to_plasma(&self) -> bool {
        #[cfg(unix)]
        {
            crate::backend::linux::handoff::can_handoff_to_plasma()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    fn linux_check_and_run_handoff(
        &self,
        req: peerparty_shell_ui::backend::LinuxHandoffRequest<'_>,
    ) -> Result<bool, BackendError> {
        let peerparty_shell_ui::backend::LinuxHandoffRequest {
            game_name,
            source,
            official_servers,
            exe,
            args,
            split_layout,
            split_custom_layout,
            split_monitor,
            split_companion,
            players,
        } = req;
        #[cfg(unix)]
        {
            let in_gs = crate::backend::linux::display::in_gamescope();
            let can_ho = crate::backend::linux::handoff::can_handoff_to_plasma();
            let drm_n = if in_gs && can_ho {
                crate::backend::linux::display::connected_drm_count()
            } else {
                0
            };
            if crate::backend::linux::handoff::companion_suppresses_handoff(
                split_companion,
                split_layout,
                split_custom_layout,
                split_monitor,
                players,
                drm_n,
            ) {
                return Ok(false);
            }
            let multi_mon = crate::backend::linux::handoff::layout_targets_multiple_monitors(
                split_layout,
                split_custom_layout,
                split_monitor,
                players,
                drm_n,
            );
            if !crate::backend::linux::handoff::needs_gamescope_handoff(
                in_gs, can_ho, players, multi_mon, drm_n,
            ) {
                return Ok(false);
            }
            let matched_steam = crate::backend::linux::scan::steam_dir()
                .map(|root| crate::backend::linux::proton::steam_libraries(&root))
                .is_some_and(|libs| {
                    crate::backend::linux::proton::match_steam_app(exe, &libs).is_some()
                });
            let requires_steam = crate::backend::linux::handoff::game_requires_steam_client(
                source == GameSource::Steam,
                matched_steam,
                official_servers,
                args,
            );
            crate::launch::shell_note(&format!(
                "handoff: classified {:?} -> requires_steam_client={requires_steam} (source={:?}, matched_steam={matched_steam}, official={})",
                game_name, source, official_servers
            ));
            crate::backend::linux::handoff::initiate_handoff(
                game_name,
                args.to_vec(),
                requires_steam,
            )
            .map_err(|e| BackendError::Handoff(e.to_string()))?;
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            let _ = (
                game_name,
                source,
                official_servers,
                exe,
                args,
                split_layout,
                split_custom_layout,
                split_monitor,
                split_companion,
                players,
            );
            Ok(false)
        }
    }

    fn set_gamescope_app_focus(&self, focused: bool) {
        #[cfg(unix)]
        peerparty_host::set_gamescope_app_focus(focused);
        #[cfg(not(unix))]
        let _ = focused;
    }

    fn generate_room_code(&self) -> String {
        peerparty_core::inet::RoomCode::generate().to_string()
    }

    fn parse_room_code(&self, raw: &str) -> Option<RoomCodeInfo> {
        peerparty_core::inet::RoomCode::parse(raw).map(|c| RoomCodeInfo {
            normalized: c.to_string(),
            fingerprint: c.fingerprint(),
        })
    }

    fn blocklist_len(&self) -> usize {
        use peerparty_core::inet::public::Blocklist;
        Blocklist::open(Blocklist::default_path()).len()
    }

    fn blocklist_clear(&self) -> Result<Vec<(String, String)>, BackendError> {
        use peerparty_core::inet::public::Blocklist;
        Blocklist::open(Blocklist::default_path())
            .clear()
            .map_err(|e| BackendError::Failed(e.to_string()))
    }

    fn blocklist_add_many(
        &self,
        entries: &[(String, String)],
    ) -> Result<Vec<(String, String)>, BackendError> {
        use peerparty_core::inet::public::Blocklist;
        Blocklist::open(Blocklist::default_path())
            .add_many(entries)
            .map_err(|e| BackendError::Failed(e.to_string()))
    }

    fn loose_game(&self, exe: &Path, source: GameSource) -> GameEntry {
        let g = peerparty_scan::scan::loose(exe, unmap_source(source));
        GameEntry {
            name: g.name,
            exe: g.exe,
            dir: g.dir,
            source: map_source(g.source),
            cover: g.cover,
            art: g.art,
        }
    }
}

const MAX_SESSION_STDERR_BYTES: usize = 256 * 1024;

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
