//! [`AppBackend`] implementation bridging `peerparty_shell_ui` to the
//! `app` binary crate (`scan`, `saves`, `update`, `log_upload`, `steamos`, `platform`,
//! `rfd`, `launch`, and Linux Gamescope/DRM/PipeWire helpers).

mod library;
mod saves;
mod session;
mod steamos_linux;
mod updates;

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui;
use peerparty_shell_ui::backend::{
    AppBackend, BackendError, CompatInfo, DiagnosticsBackend, GameEntry, GameSource,
    LibraryBackend, LinuxHandoffRequest, LogUploadStatus, PlatformBackend, RgbaImageData,
    RoomCodeInfo, RunLogAnalysisRequest, SaveOpError, SavePlayerInfo, SavesBackend, ScanEvent,
    SessionBackend, SteamIdLook, SteamosBackend, SteamosInstallReport, UpdateBackend,
    UpdateChannel, UpdateRelease, UpdateStatus,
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

impl PlatformBackend for AppBackendImpl {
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
}

impl LibraryBackend for AppBackendImpl {
    fn scan_library(
        &self,
        folders: &[PathBuf],
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Receiver<ScanEvent> {
        library::scan_library(folders, wake)
    }

    fn inspect_compat(&self, exe: &Path, dir: &Path) -> CompatInfo {
        library::inspect_compat(exe, dir)
    }

    fn find_game_root(&self, exe: &Path, folders: &[PathBuf]) -> Option<(PathBuf, bool)> {
        library::find_game_root(exe, folders)
    }

    fn list_programs(&self, dir: &Path) -> Vec<PathBuf> {
        library::list_programs(dir)
    }

    fn root_programs(&self, root: &Path) -> Vec<PathBuf> {
        library::root_programs(root)
    }

    fn steam_id_check(&self, exe: &Path, dir: &Path) -> (SteamIdLook, bool) {
        library::steam_id_check(exe, dir)
    }

    fn steam_id_missing(&self, look: &SteamIdLook, exe: &Path) -> bool {
        library::steam_id_missing(look, exe)
    }

    fn load_image_thumbnail(&self, path: &Path, size: u32) -> Option<RgbaImageData> {
        library::load_image_thumbnail(path, size)
    }

    fn load_icon_rgba(&self, exe: &Path, png: Option<&Path>, size: usize) -> Option<RgbaImageData> {
        library::load_icon_rgba(exe, png, size)
    }

    fn loose_game(&self, exe: &Path, source: GameSource) -> GameEntry {
        library::loose_game(exe, source)
    }
}

impl SavesBackend for AppBackendImpl {
    fn inspect_saves(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
    ) -> (Vec<SavePlayerInfo>, bool) {
        saves::inspect_saves(key, exe, game_dir)
    }

    fn has_later_player_saves(&self, key: &str) -> bool {
        saves::has_later_player_saves(key)
    }

    fn copy_save(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        from: u32,
        to: u32,
    ) -> Result<usize, SaveOpError> {
        saves::copy_save(key, exe, game_dir, from, to)
    }

    fn swap_saves(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        a: u32,
        b: u32,
    ) -> Result<(), SaveOpError> {
        saves::swap_saves(key, exe, game_dir, a, b)
    }

    fn reset_save(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        slot: u32,
    ) -> Result<(), SaveOpError> {
        saves::reset_save(key, exe, game_dir, slot)
    }

    fn restore_save(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        slot: u32,
        id: &str,
    ) -> Result<(), SaveOpError> {
        saves::restore_save(key, exe, game_dir, slot, id)
    }

    fn clean_save_backups(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        slot: u32,
    ) -> usize {
        saves::clean_save_backups(key, exe, game_dir, slot)
    }

    fn add_save_folder(
        &self,
        key: &str,
        exe: &Path,
        game_dir: Option<&Path>,
        dir: &Path,
    ) -> Result<(), SaveOpError> {
        saves::add_save_folder(key, exe, game_dir, dir)
    }
}

impl SessionBackend for AppBackendImpl {
    fn crt_quote(&self, arg: &str) -> String {
        session::crt_quote(arg)
    }

    fn spawn_session(
        &self,
        args: Vec<String>,
        on_exit: Box<dyn FnOnce(Option<i32>, String) + Send>,
    ) -> Result<u32, std::io::Error> {
        session::spawn_session(args, on_exit)
    }

    fn signal_invite(&self, accept: bool) -> bool {
        session::signal_invite(accept)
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
}

impl UpdateBackend for AppBackendImpl {
    fn update_status(&self) -> Option<UpdateStatus> {
        updates::update_status(&self.last_release)
    }

    fn update_available(&self) -> Option<UpdateRelease> {
        updates::update_available(&self.last_release)
    }

    fn update_busy(&self) -> bool {
        updates::update_busy()
    }

    fn update_in_addon(&self) -> bool {
        updates::update_in_addon()
    }

    fn update_now_secs(&self) -> u64 {
        updates::update_now_secs()
    }

    fn update_every_secs(&self) -> u64 {
        updates::update_every_secs()
    }

    fn update_check(&self, channel: UpdateChannel, wake: Box<dyn Fn() + Send + Sync>) {
        updates::update_check(channel, wake);
    }

    fn update_download(&self, release: &UpdateRelease, wake: Box<dyn Fn() + Send + Sync>) {
        updates::update_download(&self.last_release, release, wake);
    }

    fn update_install(&self, release: &UpdateRelease, path: &Path) -> bool {
        updates::update_install(&self.last_release, release, path)
    }

    fn update_cancel(&self) {
        updates::update_cancel();
    }

    fn update_reset(&self) {
        updates::update_reset();
    }
}

impl DiagnosticsBackend for AppBackendImpl {
    fn log_upload_status(&self) -> Option<LogUploadStatus> {
        updates::log_upload_status()
    }

    fn log_upload_has_saved_token(&self) -> bool {
        updates::log_upload_has_saved_token()
    }

    fn log_upload_recent_count(&self) -> usize {
        updates::log_upload_recent_count()
    }

    fn start_log_upload(&self, wake: Box<dyn Fn() + Send + Sync>) {
        updates::start_log_upload(wake);
    }

    fn cancel_log_upload(&self) {
        updates::cancel_log_upload();
    }

    fn sign_out_log_upload(&self) {
        updates::sign_out_log_upload();
    }

    fn analyze_run_logs(&self, req: RunLogAnalysisRequest<'_>) -> Option<RunDiagnosis> {
        session::analyze_run_logs(req)
    }
}

impl SteamosBackend for AppBackendImpl {
    fn steamos_is_steamos(&self) -> bool {
        steamos_linux::steamos_is_steamos()
    }

    fn steamos_is_registered(&self) -> bool {
        steamos_linux::steamos_is_registered()
    }

    fn steamos_build_id(&self) -> String {
        steamos_linux::steamos_build_id()
    }

    fn steamos_prompt_should_show(
        &self,
        on_steamos: bool,
        registered: bool,
        dismissed: bool,
        dismissed_ver: Option<&str>,
    ) -> bool {
        steamos_linux::steamos_prompt_should_show(on_steamos, registered, dismissed, dismissed_ver)
    }

    fn steamos_install_self(&self) -> Result<SteamosInstallReport, BackendError> {
        steamos_linux::steamos_install_self()
    }

    fn steamos_sync_if_needed(&self) -> Option<Result<String, BackendError>> {
        steamos_linux::steamos_sync_if_needed()
    }

    fn steamos_should_open_osk(&self, typing: bool, pad_mode: bool) -> bool {
        steamos_linux::steamos_should_open_osk(typing, pad_mode)
    }

    fn linux_in_gamescope(&self) -> bool {
        steamos_linux::linux_in_gamescope()
    }

    fn linux_suspend_secs(&self) -> u64 {
        steamos_linux::linux_suspend_secs()
    }

    fn linux_connected_drm_count(&self) -> usize {
        steamos_linux::linux_connected_drm_count()
    }

    fn linux_connected_drm_displays(&self) -> Vec<peerparty_rt::display::MonitorInfo> {
        steamos_linux::linux_connected_drm_displays()
    }

    fn linux_can_handoff_to_plasma(&self) -> bool {
        steamos_linux::linux_can_handoff_to_plasma()
    }

    fn linux_check_and_run_handoff(
        &self,
        req: LinuxHandoffRequest<'_>,
    ) -> Result<bool, BackendError> {
        steamos_linux::linux_check_and_run_handoff(req)
    }

    fn set_gamescope_app_focus(&self, focused: bool) {
        steamos_linux::set_gamescope_app_focus(focused);
    }
}
