//! PeerParty's launcher window, shown when peerparty.exe starts with no arguments: finds
//! the games installed on this PC (Steam, Epic, GOG, Xbox, the player's game folders,
//! programs they add, recent launches) and starts each through peerparty.exe itself,
//! with a command line.
//!
//! Three places, from the sidebar: the **Library** (pick a game, press Play; its panel
//! holds what's particular to it), **Play together** (who can join: people on this
//! network always, friends with a room code, anyone online) and **Settings** (the
//! overlay, the library's folders, languages, and everything advanced). A first run
//! opens a short setup over the library.
//!
//! Mouse, keyboard and controller all work everywhere: the controller's d-pad walks
//! the game grid, and elsewhere turns into the arrow keys, A into Enter, so it reaches
//! every control egui can focus.
//!
//! The window costs nothing while it waits: it draws only when something changes (no
//! timers while idle; controllers are read on their own thread, only while the window
//! is in front), it minimizes once a game starts (by default), and while a game it
//! started runs with the window behind, the process drops to background priority.

use peerparty_launcher_scan::compat;
pub use peerparty_launcher_ui_kit::fx;
mod game;
pub use peerparty_launcher_ui_kit::icons;
pub(crate) mod covers;
pub(crate) mod input_stage;
mod library;
pub use peerparty_launcher_scan::mainexe;
pub use peerparty_launcher_scan::scan;
pub(crate) use peerparty_launcher_ui_kit::nav;
use peerparty_launcher_ui_kit::padgate;
use peerparty_launcher_ui_kit::pads;
pub mod settings;
pub use peerparty_launcher_ui_kit::shared;
mod saves;
pub(crate) mod shell_chrome;
#[cfg(windows)]
pub(crate) mod shell_win;
pub use peerparty_launcher_rt::store;
pub use peerparty_launcher_ui_kit::theme;
mod together;
mod updates;
mod welcome;
pub(crate) use peerparty_launcher_ui_kit::widgets;

mod app_actions;
mod app_chrome;
mod app_embedded;
#[cfg(test)]
mod tests;

use app_actions::{brand_mark, compat_worker, file_uri, icon_worker, source_name, start_scan};
use app_chrome::{first_focus, hover_in};

use peerparty_core::sync::Mutex;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

#[cfg(test)]
use eframe::egui::Pos2;
#[cfg(any(windows, test))]
use eframe::egui::Rect;
use eframe::egui::{self, Color32, Margin, Sense, TextureHandle, TextureOptions, pos2, vec2};

use crate::firewall;
use crate::platform;
use crate::t;
use icons::Icon;
use scan::{Found, Game, Source};
use store::{GameOptions, Settings};
use theme::{ACCENT, TEXT};

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(windows)]
pub fn run(after_update: bool, moved: bool) -> Result<(), String> {
    shell_win::run(after_update, moved)
}

/// Computes the physical viewport width in pixels from egui's logical content width and
/// `pixels_per_point`, invariant to `zoom_factor` so dynamic dock/undock scaling
/// never oscillates.
#[cfg(any(not(windows), test))]
pub(crate) fn couch_physical_width(logical_w: f32, pixels_per_point: f32) -> Option<f32> {
    let phys = logical_w * pixels_per_point;
    (phys.is_finite() && phys >= 320.0).then_some(phys)
}

/// Computes the physical viewport `(width, height)` in pixels from egui's logical content
/// rect and `pixels_per_point`, invariant to `zoom_factor`.
#[cfg(any(not(windows), test))]
pub(crate) fn couch_physical_size(
    logical: egui::Rect,
    pixels_per_point: f32,
) -> Option<(f32, f32)> {
    let w = couch_physical_width(logical.width(), pixels_per_point)?;
    let h = logical.height() * pixels_per_point;
    (h.is_finite() && h >= 240.0).then_some((w, h))
}

/// Computes the target `pixels_per_point` for handheld / 10-foot couch sessions on a
/// display of `physical_w x physical_h` physical pixels.
///
/// Honors an explicit `PEERPARTY_UI_SCALE` override (`0.5..=3.0`). Otherwise chooses a
/// crisp 10-foot scale (`1.0` at 720p/800p handheld so the entire library + details drawer
/// fits comfortably at 1:1 native pixels, `1.2` at 1080p, `1.4` at 1440p, `2.0` at 4K)
/// and clamps so the logical viewport never shrinks below `1100x640` points.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn couch_target_ppp(
    couch: bool,
    physical_w: f32,
    physical_h: f32,
    env_override: Option<&str>,
) -> f32 {
    if let Some(raw) = env_override
        && let Ok(v) = raw.trim().parse::<f32>()
        && v.is_finite()
    {
        return v.clamp(0.5, 3.0);
    }
    if !couch {
        return 1.0;
    }
    let ideal: f32 = if physical_w >= 3200.0 && physical_h >= 1800.0 {
        2.0
    } else if physical_w >= 2400.0 && physical_h >= 1300.0 {
        1.4
    } else if physical_w >= 1800.0 && physical_h >= 960.0 {
        1.2
    } else {
        1.0
    };
    if physical_w.is_finite() && physical_h.is_finite() && physical_w > 0.0 && physical_h > 0.0 {
        let max_safe = (physical_w / 1100.0)
            .min(physical_h / 640.0)
            .clamp(0.75, 2.5);
        ideal.min(max_safe)
    } else {
        ideal
    }
}

/// Converts a desired absolute `target_ppp` into the `egui` `zoom_factor` needed to cancel
/// out `native_ppp` (preventing double-scaling when XWayland/Gamescope EDID physical-mm
/// heuristics report `native_ppp >= 2.0`).
#[cfg(any(not(windows), test))]
pub(crate) fn couch_zoom_for_native(target_ppp: f32, native_ppp: f32) -> f32 {
    let native = if native_ppp.is_finite() && native_ppp > 0.05 {
        native_ppp
    } else {
        1.0
    };
    (target_ppp / native).clamp(0.25, 4.0)
}

/// Legacy width-only wrapper retained for tests; assumes 16:10 height when height isn't passed.
#[cfg(test)]
pub(crate) fn handheld_zoom_for(couch: bool, physical_w: f32, env_override: Option<&str>) -> f32 {
    couch_target_ppp(couch, physical_w, physical_w * 0.625, env_override)
}

#[cfg(not(windows))]
pub(crate) fn want_couch_fullscreen() -> bool {
    peerparty_launcher_rt::shell_state::want_couch_fullscreen()
}

/// Minimum logical-point pointer travel required to leave controller mode, ignoring
/// synthetic initial `PointerMoved` events (winit/XWayland/Gamescope) and trackpad jitter.
pub(crate) use peerparty_launcher_ui_kit::shared::POINTER_EXIT_PAD_DIST;

/// Default non-maximized window size in logical points (fits comfortably at 1280x800).
const DEFAULT_WINDOW_SIZE: [f32; 2] = [1080.0, 700.0];

#[cfg(any(not(windows), test))]
const MIN_WINDOW_SIZE: [f32; 2] = [900.0, 560.0];

#[cfg(any(not(windows), test))]
fn configure_viewport(
    mut viewport: egui::ViewportBuilder,
    couch: bool,
    saved: Option<store::WindowPlace>,
    on_screen: impl FnOnce(f32, f32, Option<u32>) -> bool,
) -> (egui::ViewportBuilder, bool) {
    let mut centered = true;
    if couch {
        // Under Gamescope / SteamOS Game Mode, omit the large desktop minimum size so
        // winit never publishes an oversized X11 PMinSize (which causes Gamescope to
        // allocate a cropped/zoomed surface when native DPI heuristics exceed 1.0).
        viewport = viewport
            .with_inner_size(DEFAULT_WINDOW_SIZE)
            .with_min_inner_size([320.0, 240.0])
            .with_fullscreen(true)
            .with_decorations(false);
    } else {
        viewport = viewport
            .with_inner_size(DEFAULT_WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE);
        if let Some(w) = saved {
            viewport = viewport
                .with_inner_size([w.w.max(MIN_WINDOW_SIZE[0]), w.h.max(MIN_WINDOW_SIZE[1])])
                .with_maximized(w.maximized);
            // Its title bar has to be reachable: a monitor it was on may be gone.
            if on_screen(w.x + w.w / 2.0, w.y + 12.0, w.dpi) {
                viewport = viewport.with_position([w.x, w.y]);
                centered = false;
            } else {
                eprintln!(
                    "peerparty: window: its last place ({}, {}) isn't on a screen now: centred",
                    w.x, w.y
                );
            }
        } else {
            // First run: open maximized while keeping the 1080x700 fallback size for restore.
            viewport = viewport.with_maximized(true);
        }
    }
    (viewport, centered)
}

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(not(windows))]
pub fn run(after_update: bool, moved: bool) -> Result<(), String> {
    if !platform::first_launcher(after_update) {
        return Ok(());
    }
    #[cfg(unix)]
    platform::ensure_desktop_entry();
    let settings = Settings::load();
    crate::i18n::set(&settings.prefs.language);
    theme::set_effects(settings.prefs.effects);
    let couch = want_couch_fullscreen();
    // Under Gamescope XWayland, `Xft.dpi` is unset and winit falls back to XRandR EDID
    // physical millimeters (producing 2.0x on Steam Deck and 3.0x-6.0x on TVs with stub
    // EDID dimensions). Pin winit's X11 scale factor to 1.0 before any threads start so
    // `couch_target_ppp` controls effective UI scale cleanly without double-scaling.
    #[cfg(unix)]
    if couch && std::env::var_os("WINIT_X11_SCALE_FACTOR").is_none() {
        unsafe { std::env::set_var("WINIT_X11_SCALE_FACTOR", "1") };
    }
    let base = egui::ViewportBuilder::default()
        .with_title("PeerParty")
        .with_app_id("peerparty")
        .with_icon(window_icon());
    let (viewport, centered) =
        configure_viewport(base, couch, settings.window, platform::on_screen);
    let options = eframe::NativeOptions {
        viewport,
        centered,
        ..Default::default()
    };
    eframe::run_native(
        "peerparty",
        options,
        Box::new(move |cc| {
            covers::install(&cc.egui_ctx);
            theme::install_fonts(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx);
            #[cfg(unix)]
            let (screen_w, screen_h) = crate::backend::linux::display::enumerate_monitors()
                .first()
                .map_or((1280.0, 800.0), |m| (m.bounds.width as f32, m.bounds.height as f32));
            #[cfg(not(unix))]
            let (screen_w, screen_h) = (1280.0, 800.0);
            let env_scale = std::env::var(peerparty_protocol::env::UI_SCALE).ok();
            let native_ppp = cc.egui_ctx.native_pixels_per_point().unwrap_or(1.0);
            let target_ppp = couch_target_ppp(couch, screen_w, screen_h, env_scale.as_deref());
            let zoom = if couch || env_scale.is_some() {
                couch_zoom_for_native(target_ppp, native_ppp)
            } else {
                1.0
            };
            if (zoom - 1.0).abs() > 0.001 {
                cc.egui_ctx.set_zoom_factor(zoom);
            }
            if couch {
                eprintln!(
                    "peerparty: ui: couch scale init phys={}x{} native_ppp={native_ppp:.2} target_ppp={target_ppp:.2} zoom={zoom:.3}",
                    screen_w.round() as u32,
                    screen_h.round() as u32,
                );
            }
            let mut app = App::new(cc.egui_ctx.clone(), settings);
            app.window.couch_mode = couch;
            app.window.last_couch_phys_w = screen_w.round() as u32;
            app.window.last_couch_phys_h = screen_h.round() as u32;
            app.window.last_couch_native_milli = (native_ppp * 1000.0).round() as u32;
            app.window.last_couch_zoom = zoom;
            if couch || app.steamos.on_steamos {
                app.nav.pad_mode = true;
                widgets::set_nav_mode(true);
            }
            if moved {
                app.say(t!("settings.portable_moved", folder = platform::data_dir().display()), true);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

/// Three linked nodes on a rounded tile: a party of peers (`icon_art`, which the exe's
/// icon is drawn from too).
#[cfg(not(windows))]
fn window_icon() -> egui::IconData {
    let n = 128;
    egui::IconData {
        rgba: crate::icon_art::icon_rgba(n),
        width: n as u32,
        height: n as u32,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Library,
    Together,
    Settings,
}

impl View {
    const ALL: [View; 3] = [View::Library, View::Together, View::Settings];

    fn name(self) -> &'static str {
        match self {
            View::Library => t!("nav.library"),
            View::Together => t!("nav.together"),
            View::Settings => t!("nav.settings"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            View::Library => Icon::Library,
            View::Together => Icon::People,
            View::Settings => Icon::Settings,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Category {
    All,
    Recent,
    Multiplayer,
    Source(Source),
    Hidden,
}

enum IconSlot {
    Loading,
    Ready(TextureHandle),
    Missing,
}

struct Session {
    id: u64,
    key: String,
    name: String,
    player: u8,
    /// Number of players inside one split-screen session (0 for a normal single-copy process).
    split_players: u8,
    started: Instant,
    started_wall: SystemTime,
    user_closed: bool,
    stderr: Arc<Mutex<String>>,
    /// peerparty.exe's process id: Close all reaches it by `platform::close_game`.
    pid: u32,
}

/// After a game is started, Play does nothing for it for this long (see `play`).
const START_GUARD: Duration = Duration::from_secs(10);

struct PendingStart {
    at: Instant,
    key: String,
    name: String,
    args: Vec<String>,
    player: u8,
}

enum Action {
    Select(String),
    Play(String),
    Hide(String, bool),
    Reveal(PathBuf),
    MakeBat(String),
    /// Let the game through Windows Firewall (and on public networks too).
    FixFirewall(PathBuf, bool),
    /// The Saves card's (saves.rs).
    Saves(String, saves::Op),
    /// Start a one-click GitHub Gist log upload and jump to Settings > Help.
    UploadLogs,
    /// Dismiss the post-run diagnostic banner for a game.
    DismissDiag(String),
}

/// Destructive two-step confirmation buttons protected by controller hold-to-confirm.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DangerConfirm {
    CloseAll = 0,
    LeaveRoom = 1,
    UnblockAll = 2,
}

impl DangerConfirm {
    pub(super) const ALL: [DangerConfirm; 3] = [
        DangerConfirm::CloseAll,
        DangerConfirm::LeaveRoom,
        DangerConfirm::UnblockAll,
    ];
}

/// Visual tone and lifetime for a floating snackbar message.
pub(crate) use peerparty_launcher_shell_ui::{
    EmbeddedLibraryOutcome, SnackTone, SwitchGameRequest,
};

/// A short message at the bottom of the window.
struct Snack {
    text: String,
    tone: SnackTone,
    at: Instant,
}

impl Snack {
    /// How long it shows. A problem stays until it's dismissed (or another snack takes
    /// its place): some are instructions to follow, like the firewall fix's.
    fn lasts(&self) -> Option<Duration> {
        match self.tone {
            SnackTone::Ok => Some(Duration::from_secs(5)),
            SnackTone::PadConnected | SnackTone::PadDisconnected => Some(Duration::from_secs(4)),
            SnackTone::Error => None,
        }
    }
}

/// What the icon thread is asked: a game's icon (its folder's icon.png, else its
/// program's), and the colour its picture glows with.
struct IconJob {
    key: String,
    exe: PathBuf,
    png: Option<PathBuf>,
    picture: Option<PathBuf>,
}

struct IconDone {
    key: String,
    icon: Option<platform::Rgba>,
    glow: Option<Color32>,
}

/// Static compatibility scan request for one game, off the UI thread.
pub(super) struct CompatJob {
    pub(super) key: String,
    pub(super) exe: PathBuf,
    pub(super) dir: PathBuf,
}

pub(super) struct CompatDone {
    pub(super) key: String,
    pub(super) exe: PathBuf,
    pub(super) info: compat::CompatInfo,
}

/// Pending background post-run diagnostic job.
pub(super) struct PendingDiag {
    pub(super) key: String,
    pub(super) players: u8,
    pub(super) run_duration: Duration,
    pub(super) rx: Receiver<crate::diagnostics::RunDiagnosis>,
}

/// Async per-game folder program list (`mainexe::programs`), loaded off the UI thread
/// when the program picker menu opens.
#[derive(Default)]
pub(super) enum ProgramsState {
    #[default]
    Empty,
    Loading(String, Vec<PathBuf>, Receiver<Vec<PathBuf>>),
    Ready(String, Vec<PathBuf>),
}

/// Async root-folder executable scan (`mainexe::root_programs`), loaded off the UI thread
/// when viewing a folder game whose auto-picked program lives in a subfolder.
#[derive(Default)]
pub(super) enum RootExesState {
    #[default]
    Empty,
    Loading(String, Receiver<Vec<PathBuf>>),
    Ready(String, Vec<PathBuf>),
}

/// Scanned games, recent history, filter, search, and selection state.
struct LibraryState {
    scanned: Vec<Game>,
    /// A rescan's finds so far: they replace `scanned` once it's done, so the library
    /// (its filter, the open game) doesn't empty out while it runs.
    rescanned: Option<Vec<Game>>,
    entries: Vec<Game>,
    recent: HashMap<String, u64>,
    scanning: bool,
    found_rx: Receiver<Found>,
    category: Category,
    search: String,
    selected: Option<String>,
    /// Columns in the grid as last drawn (up / down move by a row).
    grid_cols: usize,
    /// Scroll the grid to the selected game.
    scroll_to_selected: bool,
    focus_search: bool,
    /// Widget ID of the Library search input this frame (for search-to-results controller flow).
    search_id: Option<egui::Id>,
    /// Selection active right before focusing search via controller, restored on B cancel.
    pre_search_selected: Option<String>,
    /// The top bar's controls this frame (search, view toggle, rescan, add).
    top_bar_ids: HashSet<egui::Id>,
    /// Category chip IDs this frame (below top_bar, above SteamOS banner / grid).
    chip_ids: HashSet<egui::Id>,
    /// SteamOS setup banner button IDs this frame (below chips, above grid).
    steamos_banner_ids: HashSet<egui::Id>,
    /// Primary button ID of the SteamOS setup banner when visible & interactive.
    steamos_banner_first: Option<egui::Id>,
    /// First interactive button ID in `empty_state` (`Clear` or `Add game`) when shown.
    empty_state_first: Option<egui::Id>,
    /// Rect of the right-side Game Details drawer when open this frame.
    details_rect: Option<egui::Rect>,
    /// The programs in a game's folder (`mainexe::programs`), scanned off the UI thread
    /// when its panel's program list opens.
    programs: ProgramsState,
    /// Non-tool `.exe` files in a scanned game's root folder (`mainexe::root_programs`),
    /// scanned off the UI thread while its panel is open so a subfolder pick can offer a
    /// subtle root-folder hint without stalling on disk I/O.
    root_exes: RootExesState,
    /// Static SDK & anti-cheat scan results keyed by `store::key_of(&g.exe)`.
    compat: HashMap<String, compat::CompatInfo>,
    /// Game keys already queued for static compatibility inspection.
    compat_queued: HashSet<String>,
    compat_tx: Option<Sender<CompatJob>>,
    compat_rx: Receiver<CompatDone>,
    /// Monotonic counters bumped when `entries` or `compat` change, paired with
    /// lightweight structural signatures so direct mutations in tests also invalidate.
    entries_gen: u64,
    compat_gen: u64,
    /// Cached normalized keys/names, hidden/added sets, category counts, and filtered
    /// visible indices so steady-state frames do no per-entry `store::key_of` or
    /// `to_lowercase` allocations.
    cache: Mutex<LibraryCache>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct EntriesSig {
    rev: u64,
    ptr: usize,
    len: usize,
    first: u64,
    last: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CountsSig {
    entries: EntriesSig,
    recent: u64,
    compat_gen: u64,
    compat_len: usize,
    hidden: u64,
    added: u64,
}

#[derive(Default)]
struct LibraryCache {
    entries_sig: Option<EntriesSig>,
    entry_keys: Vec<Arc<str>>,
    entry_names_lower: Vec<String>,
    key_to_index: HashMap<Arc<str>, usize>,
    hidden_sig: Option<u64>,
    hidden_keys: HashSet<String>,
    added_sig: Option<u64>,
    added_keys: HashSet<String>,
    counts_sig: Option<CountsSig>,
    categories: Vec<(Category, usize)>,
    visible_sig: Option<CountsSig>,
    visible_shown: Option<Category>,
    visible_search: String,
    visible: Vec<usize>,
}

fn hash_one<T: std::hash::Hash>(val: &T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    val.hash(&mut h);
    h.finish()
}

fn entries_sig(rev: u64, entries: &[Game]) -> EntriesSig {
    let entry_hash = |g: &Game| hash_one(&(&g.exe, &g.name, g.source));
    EntriesSig {
        rev,
        ptr: entries.as_ptr() as usize,
        len: entries.len(),
        first: entries.first().map_or(0, entry_hash),
        last: entries.last().map_or(0, entry_hash),
    }
}

fn recent_sig(recent: &HashMap<String, u64>) -> u64 {
    let mut acc = recent.len() as u64;
    for (k, v) in recent {
        acc = acc.wrapping_add(hash_one(&(k.as_str(), *v)));
    }
    acc
}

fn in_category_cached(
    g: &Game,
    key: &str,
    c: Category,
    hidden: &HashSet<String>,
    added: &HashSet<String>,
    recent: &HashMap<String, u64>,
    compat: &HashMap<String, compat::CompatInfo>,
) -> bool {
    let is_hidden = hidden.contains(key);
    match c {
        Category::Hidden => is_hidden,
        _ if is_hidden => false,
        Category::All => true,
        Category::Recent => recent.contains_key(key),
        Category::Multiplayer => compat
            .get(key)
            .is_some_and(compat::CompatInfo::is_multiplayer_ready),
        Category::Source(s) => g.source == s && !(s == Source::Added && !added.contains(key)),
    }
}

impl LibraryCache {
    fn sync_entries(&mut self, rev: u64, entries: &[Game]) -> EntriesSig {
        let sig = entries_sig(rev, entries);
        if self.entries_sig != Some(sig) {
            self.entries_sig = Some(sig);
            self.entry_keys.clear();
            self.entry_keys.reserve(entries.len());
            self.entry_names_lower.clear();
            self.entry_names_lower.reserve(entries.len());
            self.key_to_index.clear();
            self.key_to_index.reserve(entries.len());
            for (i, g) in entries.iter().enumerate() {
                let key: Arc<str> = Arc::from(store::key_of(&g.exe));
                self.key_to_index.entry(Arc::clone(&key)).or_insert(i);
                self.entry_keys.push(key);
                self.entry_names_lower.push(g.name.to_lowercase());
            }
        }
        sig
    }

    fn sync_hidden(&mut self, hidden: &[String]) -> u64 {
        let sig = hash_one(&hidden);
        if self.hidden_sig != Some(sig) {
            self.hidden_sig = Some(sig);
            self.hidden_keys.clear();
            self.hidden_keys.extend(hidden.iter().cloned());
        }
        sig
    }

    fn sync_added(&mut self, added: &[PathBuf]) -> u64 {
        let sig = hash_one(&added);
        if self.added_sig != Some(sig) {
            self.added_sig = Some(sig);
            self.added_keys.clear();
            self.added_keys
                .extend(added.iter().map(|p| store::key_of(p)));
        }
        sig
    }

    fn sync_counts(&mut self, lib: &LibraryState, settings: &Settings) -> CountsSig {
        let entries = self.sync_entries(lib.entries_gen, &lib.entries);
        let hidden = self.sync_hidden(&settings.hidden);
        let added = self.sync_added(&settings.added);
        let sig = CountsSig {
            entries,
            recent: recent_sig(&lib.recent),
            compat_gen: lib.compat_gen,
            compat_len: lib.compat.len(),
            hidden,
            added,
        };
        if self.counts_sig != Some(sig) {
            let mut counts: [(Category, usize); 10] = [
                (Category::All, 0),
                (Category::Recent, 0),
                (Category::Multiplayer, 0),
                (Category::Source(Source::Steam), 0),
                (Category::Source(Source::Epic), 0),
                (Category::Source(Source::Gog), 0),
                (Category::Source(Source::Xbox), 0),
                (Category::Source(Source::Folder), 0),
                (Category::Source(Source::Added), 0),
                (Category::Hidden, 0),
            ];
            for (i, g) in lib.entries.iter().enumerate() {
                let key = self.entry_keys[i].as_ref();
                for (c, n) in counts.iter_mut() {
                    if in_category_cached(
                        g,
                        key,
                        *c,
                        &self.hidden_keys,
                        &self.added_keys,
                        &lib.recent,
                        &lib.compat,
                    ) {
                        *n += 1;
                    }
                }
            }
            self.categories.clear();
            for &(c, n) in &counts {
                if matches!(c, Category::All | Category::Recent) || n > 0 {
                    self.categories.push((c, n));
                }
            }
            self.counts_sig = Some(sig);
        }
        sig
    }

    fn sync_visible(&mut self, lib: &LibraryState, settings: &Settings) {
        let sig = self.sync_counts(lib, settings);
        let shown = lib.shown();
        if self.visible_sig == Some(sig)
            && self.visible_shown == Some(shown)
            && self.visible_search == lib.search
        {
            return;
        }
        let needle = lib.search.trim().to_lowercase();
        self.visible.clear();
        for (i, g) in lib.entries.iter().enumerate() {
            let key = self.entry_keys[i].as_ref();
            if in_category_cached(
                g,
                key,
                shown,
                &self.hidden_keys,
                &self.added_keys,
                &lib.recent,
                &lib.compat,
            ) && (needle.is_empty()
                || self.entry_names_lower[i].contains(&needle)
                || key.contains(&needle))
            {
                self.visible.push(i);
            }
        }
        if shown == Category::Recent {
            let keys = &self.entry_keys;
            self.visible
                .sort_by_key(|&i| std::cmp::Reverse(lib.recent.get(keys[i].as_ref()).copied()));
        }
        self.visible_sig = Some(sig);
        self.visible_shown = Some(shown);
        self.visible_search.clear();
        self.visible_search.push_str(&lib.search);
    }
}

impl LibraryState {
    fn is_header_id(&self, id: egui::Id) -> bool {
        self.top_bar_ids.contains(&id)
            || self.chip_ids.contains(&id)
            || self.steamos_banner_ids.contains(&id)
    }

    fn new(ctx: &egui::Context, folders: Vec<PathBuf>, scan: bool) -> LibraryState {
        let (found_tx, found_rx) = channel();
        if scan {
            start_scan(ctx, folders, found_tx);
        }
        let (compat_tx, compat_rx) = if scan {
            let (tx, rx) = compat_worker(ctx.clone());
            (Some(tx), rx)
        } else {
            let (_tx, rx) = channel();
            (None, rx)
        };
        let mut lib = LibraryState {
            scanned: Vec::new(),
            rescanned: None,
            entries: Vec::new(),
            recent: HashMap::new(),
            scanning: scan,
            found_rx,
            category: Category::All,
            search: String::new(),
            selected: None,
            grid_cols: 1,
            scroll_to_selected: false,
            focus_search: false,
            search_id: None,
            pre_search_selected: None,
            top_bar_ids: HashSet::new(),
            chip_ids: HashSet::new(),
            steamos_banner_ids: HashSet::new(),
            steamos_banner_first: None,
            empty_state_first: None,
            details_rect: None,
            programs: ProgramsState::Empty,
            root_exes: RootExesState::Empty,
            compat: HashMap::new(),
            compat_queued: HashSet::new(),
            compat_tx,
            compat_rx,
            entries_gen: 0,
            compat_gen: 0,
            cache: Mutex::new(LibraryCache::default()),
        };
        lib.reload_recent();
        if !lib.recent.is_empty() {
            lib.category = Category::Recent;
        }
        lib
    }

    fn reload_recent(&mut self) {
        self.recent = store::recent()
            .into_iter()
            .map(|r| (store::key_of(&r.exe), r.when))
            .collect();
    }

    fn rebuild(&mut self, settings: &Settings) {
        let mut seen = HashSet::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        let mut out: Vec<Game> = Vec::new();
        for g in &self.scanned {
            let key = store::key_of(&g.exe);
            if seen.insert(key.clone()) {
                at.insert(key, out.len());
                out.push(g.clone());
            } else if g.source == Source::Folder {
                let e = &mut out[at[&key]];
                if matches!(e.source, Source::Gog | Source::Epic) {
                    e.source = Source::Folder;
                    if e.art.is_none() {
                        e.art = g.art.clone();
                    }
                }
            }
        }
        for exe in &settings.added {
            if exe.is_file() && seen.insert(store::key_of(exe)) {
                out.push(scan::loose(exe, Source::Added));
            }
        }
        // A launch of a program that's part of a library game (the one picked in place
        // of its found one, or one an earlier scan took for it) is that game's.
        let picked: HashMap<String, String> = settings
            .games
            .iter()
            .filter_map(|(k, o)| Some((store::key_of(o.exe.as_deref()?), k.clone())))
            .collect();
        let launches = store::recent();
        for r in &launches {
            let key = store::key_of(&r.exe);
            if r.exe.is_file()
                && !picked.contains_key(&key)
                && owner(&out, &key).is_none()
                && seen.insert(key)
            {
                out.push(scan::loose(&r.exe, Source::Added));
            }
        }
        out.sort_by_key(|g| g.name.to_lowercase());
        let mut recent: HashMap<String, u64> = HashMap::new();
        for r in launches {
            let key = store::key_of(&r.exe);
            let game = if out.iter().any(|g| store::key_of(&g.exe) == key) {
                Some(key.clone())
            } else {
                None
            };
            let game = game
                .or_else(|| picked.get(&key).cloned())
                .or_else(|| owner(&out, &key))
                .unwrap_or(key);
            let when = recent.entry(game).or_insert(r.when);
            *when = (*when).max(r.when);
        }
        self.recent = recent;
        self.entries = out;
        self.entries_gen = self.entries_gen.wrapping_add(1);
        if let Some(tx) = &self.compat_tx {
            for g in &self.entries {
                let key = store::key_of(&g.exe);
                if self.compat_queued.insert(key.clone()) {
                    let exe = settings.options(&key).exe.unwrap_or_else(|| g.exe.clone());
                    let _ = tx.send(CompatJob {
                        key,
                        exe,
                        dir: g.dir.clone(),
                    });
                }
            }
        }
    }

    fn rescan(&mut self, ctx: &egui::Context, settings: &Settings) {
        let (tx, rx) = channel();
        self.found_rx = rx;
        self.rescanned = Some(Vec::new());
        self.scanning = true;
        self.root_exes = RootExesState::Empty;
        self.programs = ProgramsState::Empty;
        self.compat_queued.clear();
        if self.compat_tx.is_none() {
            let (ctx_tx, ctx_rx) = compat_worker(ctx.clone());
            self.compat_tx = Some(ctx_tx);
            self.compat_rx = ctx_rx;
        }
        start_scan(ctx, settings.folders.clone(), tx);
        self.reload_recent();
        self.rebuild(settings);
    }

    /// Drains any completed async per-game folder scans (`root_exes` / `programs`) so
    /// abandoning the details drawer or folding Advanced never leaves a `Loading` state
    /// stuck forever. Returns `true` if any state transitioned.
    pub(super) fn poll_game_scans(&mut self) -> bool {
        let mut changed = false;
        let mut root_finished: Option<(String, Vec<PathBuf>)> = None;
        if let RootExesState::Loading(k, rx) = &self.root_exes {
            match rx.try_recv() {
                Ok(list) => root_finished = Some((k.clone(), list)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => root_finished = Some((k.clone(), Vec::new())),
            }
        }
        if let Some((k, list)) = root_finished {
            self.root_exes = RootExesState::Ready(k, list);
            changed = true;
        }
        let mut prog_finished: Option<(String, Vec<PathBuf>)> = None;
        if let ProgramsState::Loading(k, seed, rx) = &self.programs {
            match rx.try_recv() {
                Ok(list) => prog_finished = Some((k.clone(), list)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => prog_finished = Some((k.clone(), seed.clone())),
            }
        }
        if let Some((k, list)) = prog_finished {
            self.programs = ProgramsState::Ready(k, list);
            changed = true;
        }
        changed
    }

    /// True once a scan has finished.
    fn poll_scan(&mut self, settings: &Settings) -> bool {
        let mut changed = false;
        let mut done = false;
        while let Ok(c) = self.compat_rx.try_recv() {
            let matches_current = self.game(&c.key).is_some_and(|g| {
                settings.options(&c.key).exe.as_deref().unwrap_or(&g.exe) == c.exe.as_path()
            });
            if matches_current {
                self.compat.insert(c.key, c.info);
                self.compat_gen = self.compat_gen.wrapping_add(1);
            }
        }
        while let Ok(f) = self.found_rx.try_recv() {
            match f {
                Found::Game(g) => match self.rescanned.as_mut() {
                    Some(r) => r.push(g),
                    None => {
                        self.scanned.push(g);
                        changed = true;
                    }
                },
                Found::Done => {
                    if let Some(r) = self.rescanned.take() {
                        self.scanned = r;
                    }
                    self.scanning = false;
                    changed = true;
                    done = true;
                }
            }
        }
        if changed {
            self.rebuild(settings);
        }
        if done {
            let mut cache = self.cache.lock();
            cache.sync_entries(self.entries_gen, &self.entries);
            let before = self.compat.len();
            self.compat
                .retain(|k, _| cache.key_to_index.contains_key(k.as_str()));
            if self.compat.len() != before {
                self.compat_gen = self.compat_gen.wrapping_add(1);
            }
        }
        done
    }

    fn entry_key(&self, index: usize) -> Arc<str> {
        let mut cache = self.cache.lock();
        cache.sync_entries(self.entries_gen, &self.entries);
        Arc::clone(&cache.entry_keys[index])
    }

    fn game(&self, key: &str) -> Option<&Game> {
        let idx = {
            let mut cache = self.cache.lock();
            cache.sync_entries(self.entries_gen, &self.entries);
            cache.key_to_index.get(key).copied()
        };
        idx.and_then(|i| self.entries.get(i))
    }
}

/// The key of the library game in `games` whose folder holds the program `exe_key` (a
/// `key_of`), the innermost such folder. A game added by hand owns no folder: its folder
/// is only where its program happens to be.
fn owner(games: &[Game], exe_key: &str) -> Option<String> {
    let exe = Path::new(exe_key);
    games
        .iter()
        .filter(|g| {
            g.source != Source::Added
                && !g.dir.as_os_str().is_empty()
                && store::key_of(&g.exe) != exe_key
        })
        .filter(|g| exe.starts_with(store::key_of(&g.dir)))
        .max_by_key(|g| g.dir.components().count())
        .map(|g| store::key_of(&g.exe))
}

/// Options and Hide kept under a program an earlier scan took for a game (a tool in its
/// folder, before the rules knew better) moved to the program found now, so a better
/// pick keeps what the player set. True if any moved.
fn rekey_moved(settings: &mut Settings, games: &[Game]) -> bool {
    let keys: HashSet<String> = games.iter().map(|g| store::key_of(&g.exe)).collect();
    let mut moved = false;
    let mut stale: Vec<String> = settings
        .games
        .keys()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    stale.sort();
    for old in stale {
        let Some(new) = owner(games, &old) else {
            continue;
        };
        if settings.games.contains_key(&new) {
            continue;
        }
        let Some(mut o) = settings.games.remove(&old) else {
            continue;
        };
        // Picked by hand in place of the one found then: now it's the one found.
        o.exe = o.exe.filter(|e| store::key_of(e) != new);
        eprintln!(
            "peerparty: library: {old}: its options now belong to {new}, the program found for its game"
        );
        settings.games.insert(new, o);
        moved = true;
    }
    let stale: Vec<String> = settings
        .hidden
        .iter()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    for old in stale {
        let Some(new) = owner(games, &old) else {
            continue;
        };
        settings.hidden.retain(|h| *h != old);
        if !settings.hidden.contains(&new) {
            eprintln!(
                "peerparty: library: {old}: hidden, so {new} (the program found for its game) is too"
            );
            settings.hidden.push(new);
        }
        moved = true;
    }
    moved
}

impl LibraryState {
    /// The filter the grid is showing: a search looks through All, whichever filter was
    /// picked (in Hidden it looks through the hidden games, which All leaves out).
    fn shown(&self) -> Category {
        if self.search.trim().is_empty() || self.category == Category::Hidden {
            self.category
        } else {
            Category::All
        }
    }

    /// Picks a filter. A search goes on in All and Hidden; any other filter clears it,
    /// since while it's there the grid would show All instead.
    fn pick_category(&mut self, c: Category) {
        if !matches!(c, Category::All | Category::Hidden) {
            self.search.clear();
        }
        self.pre_search_selected = None;
        self.category = c;
    }
}

struct CloseConfirm {
    focus: bool,
}

/// Running game sessions, queued second copies, and per-start save-copy toggles.
struct SessionManager {
    sessions: Vec<Session>,
    next_session: u64,
    ended_tx: Sender<(u64, Option<i32>)>,
    ended_rx: Receiver<(u64, Option<i32>)>,
    pending: Vec<PendingStart>,
    /// Close all on the Now playing card asked first: Close all again closes everything.
    confirm_close: Option<CloseConfirm>,
    peerparty: PathBuf,
    /// The Play button's spark: when it was pressed, and a seed for its arcs.
    spark: Option<(Instant, u64)>,
    /// In background mode (a game runs, the window is behind it).
    background: bool,
    /// Live child session count shared with waiter threads so the last exiting session in
    /// Gamescope restores the hidden launcher window directly via `ViewportCommand`.
    #[cfg(unix)]
    live_children: Arc<std::sync::atomic::AtomicUsize>,
}

impl SessionManager {
    fn new() -> SessionManager {
        let (ended_tx, ended_rx) = channel();
        let peerparty = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("peerparty.exe"));
        SessionManager {
            sessions: Vec::new(),
            next_session: 1,
            ended_tx,
            ended_rx,
            pending: Vec::new(),
            confirm_close: None,
            peerparty,
            spark: None,
            background: false,
            #[cfg(unix)]
            live_children: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn running(&self, key: &str) -> Vec<u8> {
        let mut p: Vec<u8> = Vec::new();
        for s in self.sessions.iter().filter(|s| s.key == key) {
            let count = s.split_players.max(1);
            for offset in 0..count {
                p.push(s.player.saturating_add(offset));
            }
        }
        p.sort();
        p
    }

    /// Starts peerparty.exe for a game; a thread of its own waits for it to end.
    fn spawn(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        name: &str,
        args: Vec<String>,
        player: u8,
        split_players: u8,
    ) -> Result<(), std::io::Error> {
        let mut cmd = Command::new(&self.peerparty);
        cmd.arg("--why")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        cmd.env(
            peerparty_protocol::env::LAUNCHER_PID,
            std::process::id().to_string(),
        );
        let mut child = platform::quiet(&mut cmd).spawn()?;
        let pid = child.id();
        let id = self.next_session;
        self.next_session += 1;
        let stderr = Arc::new(Mutex::new(String::new()));
        let pipe = child.stderr.take();
        let sink = stderr.clone();
        let tx = self.ended_tx.clone();
        let ctx = ctx.clone();
        #[cfg(unix)]
        let restore_gamescope = crate::backend::linux::display::in_gamescope();
        #[cfg(unix)]
        let live_children = {
            self.live_children
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.live_children.clone()
        };
        std::thread::spawn(move || {
            if let Some(mut pipe) = pipe {
                let mut buf = String::new();
                let _ = pipe.read_to_string(&mut buf);
                sink.lock().push_str(&buf);
            }
            let code = child.wait().ok().and_then(|s| s.code());
            let _ = tx.send((id, code));
            #[cfg(unix)]
            if live_children.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1
                && restore_gamescope
            {
                crate::host::set_gamescope_launcher_focus(true);
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            ctx.request_repaint();
        });
        self.sessions.push(Session {
            id,
            key: key.into(),
            name: name.into(),
            player,
            split_players,
            started: Instant::now(),
            started_wall: SystemTime::now(),
            user_closed: false,
            stderr,
            pid,
        });
        Ok(())
    }

    /// Close all on the Now playing card: returns how many running copies were asked to close.
    fn close_all(&mut self) -> usize {
        self.pending.clear();
        let mut asked = 0;
        for s in &mut self.sessions {
            s.user_closed = true;
            if platform::close_game(s.pid) {
                asked += 1;
            }
        }
        asked
    }
}

/// Async icon and glow color cache loaded off the UI thread.
struct IconLoader {
    tx: Sender<IconJob>,
    rx: Receiver<IconDone>,
    icons: HashMap<String, IconSlot>,
    glows: HashMap<String, Color32>,
}

impl IconLoader {
    fn start(ctx: egui::Context) -> IconLoader {
        let (tx, rx) = icon_worker(ctx);
        IconLoader {
            tx,
            rx,
            icons: HashMap::new(),
            glows: HashMap::new(),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut any = false;
        while let Ok(done) = self.rx.try_recv() {
            any = true;
            let slot = match done.icon {
                Some(rgba) => {
                    let img = egui::ColorImage::from_rgba_unmultiplied(
                        [rgba.width, rgba.height],
                        &rgba.pixels,
                    );
                    IconSlot::Ready(ctx.load_texture(&done.key, img, TextureOptions::LINEAR))
                }
                None => IconSlot::Missing,
            };
            if let Some(c) = done.glow {
                self.glows.insert(done.key.clone(), c);
            }
            self.icons.insert(done.key, slot);
        }
        any
    }

    /// The colour a game's light takes: its picture's, else one from its name.
    fn glow_of(&self, g: &Game, key: &str) -> Color32 {
        self.glows
            .get(key)
            .copied()
            .unwrap_or_else(|| theme::mix(theme::tint_for(&g.name), Color32::WHITE, 0.35))
    }
}

/// Controller & keyboard navigation state.
struct InputNav {
    /// Controllers, for picking a game from the couch.
    pads: pads::PadThread,
    /// Which presses count (only while this window is in front).
    pad_gate: padgate::PadGate,
    repeat: shared::RepeatTimer,
    /// Hold-to-repeat timer for LT/RT Library page-jump navigation.
    trig_repeat: shared::RepeatTimer,
    /// Controller presses for the game grid, from the input hook.
    pad_fire: u32,
    /// Page-jump delta (`-1` LT, `+1` RT) queued for the Library grid/list.
    pad_page_jump: i32,
    /// Smooth vertical scroll delta (egui points/frame) from right-stick deflection.
    pad_scroll_y: f32,
    /// The controller was the last thing used (its hints show).
    pad_mode: bool,
    /// Anchor pointer position used to ignore synthetic startup/refocus `PointerMoved`
    /// events and sub-threshold jitter while `pad_mode` is active.
    last_pointer_pos: Option<egui::Pos2>,
    /// The first control of the page just opened takes the focus (controller, keyboard).
    focus_first: bool,
    /// The game panel's Play button takes the focus.
    focus_play: bool,
    /// Returns focus to `Configure…` in the game drawer after closing `InputStage`.
    focus_configure: bool,
    /// Focus saved before opening a modal (e.g. `InputStage`) so dismissal restores it.
    saved_focus: Option<egui::Id>,
    /// Interactive control IDs inside `unified_top_bar` this frame.
    shell_bar_ids: HashSet<egui::Id>,
    /// Debounce timestamp for explicit `A`-press Steam OSK invocation (prevents spam).
    osk_last_at: Option<Instant>,
    /// Snapshot of connected controllers (`(id, label)`) and generation counter for toasts.
    known_pads: Vec<(String, String)>,
    known_pads_gen: u64,
    /// Startup timestamp so initial controller enumeration never triggers a connect toast.
    started_at: Instant,
    /// Focus-delta haptic tracking: fires `Haptic::Tick` only when focus or a focused
    /// control's value actually changes after forwarding directional controller keys.
    nav_haptic_armed: bool,
    nav_prev_focus: Option<egui::Id>,
    /// Active destructive confirmation button IDs indexed by `DangerConfirm as usize` + hold state.
    danger_confirm_btns: [Option<egui::Id>; 3],
    close_hold: shared::HoldConfirm,
    /// Recording the overlay's controller chord (Settings > Overlay): when it began, the
    /// buttons held, and since when. The controller doesn't navigate meanwhile.
    recording: Option<(Instant, u32, Instant)>,
    /// Detecting a physical device for a split-screen player: `(game_key, player_slot, armed)`.
    /// While active, controller presses bind that player instead of navigating the launcher.
    binding_input: Option<(String, usize, bool)>,
}

impl InputNav {
    fn start(ctx: egui::Context) -> InputNav {
        InputNav {
            pads: pads::PadThread::start(ctx),
            pad_gate: padgate::PadGate::default(),
            repeat: shared::RepeatTimer::default(),
            trig_repeat: shared::RepeatTimer::with_cadence(
                Duration::from_millis(360),
                Duration::from_millis(240),
            ),
            pad_fire: 0,
            pad_page_jump: 0,
            pad_scroll_y: 0.0,
            pad_mode: false,
            last_pointer_pos: None,
            focus_first: false,
            focus_play: false,
            focus_configure: false,
            saved_focus: None,
            shell_bar_ids: HashSet::new(),
            osk_last_at: None,
            known_pads: Vec::new(),
            known_pads_gen: 0,
            started_at: Instant::now(),
            nav_haptic_armed: false,
            nav_prev_focus: None,
            danger_confirm_btns: [None; 3],
            close_hold: shared::HoldConfirm::default(),
            recording: None,
            binding_input: None,
        }
    }
}

/// Async Steam app-id check for one program (steamid.rs), so opening a large game folder
/// never blocks the UI thread.
pub(super) enum SteamIdState {
    Checking(Receiver<(crate::steamid::Game, bool)>),
    Ready {
        look: crate::steamid::Game,
        missing: bool,
        at: Instant,
        recheck: Option<Receiver<bool>>,
    },
}

/// Background system checks: Windows Firewall, Steam app ids, invites, and update notices.
/// The `update_*` fields are orthogonal UI/prompt latches rather than a single state machine
/// (update lifecycle state lives in `updater::Updater`).
struct SystemChecks {
    /// Reads Windows Firewall's rules for the warnings.
    firewall: firewall::Checker,
    /// "Also on public networks" for the firewall fix.
    fw_public: bool,
    /// A firewall fix under way: what to say when it's done, and whether it worked.
    fixing: Option<Receiver<(String, bool)>>,
    /// The "Invite players at home" button's answer, while it is awaited.
    inviting: Option<Receiver<bool>>,
    /// Per program: async Steam app-id check state (steamid.rs).
    steam_ids: HashMap<PathBuf, SteamIdState>,
    /// The real window, not a test's or a preview's: it may ask GitHub for updates.
    live: bool,
    /// Whether the startup update check has already run during this launch.
    startup_update_checked: bool,
    /// The newer version already announced.
    update_told: Option<String>,
    /// The newer version whose startup update modal was dismissed for this session.
    update_modal_dismissed: Option<String>,
    /// Whether the update modal has already claimed initial focus on open.
    update_modal_focused: bool,
    /// Install and restart automatically as soon as the in-flight download verifies.
    update_auto_install: bool,
    /// Tracks whether an async update check/download was running on the previous embedded step
    /// so the completion frame always triggers a redraw.
    update_was_busy: bool,
}

impl SystemChecks {
    fn new(live: bool) -> SystemChecks {
        SystemChecks {
            firewall: firewall::Checker::default(),
            fw_public: false,
            fixing: None,
            inviting: None,
            steam_ids: HashMap::new(),
            live,
            startup_update_checked: false,
            update_told: None,
            update_modal_dismissed: None,
            update_modal_focused: false,
            update_auto_install: false,
            update_was_busy: false,
        }
    }
}

/// Lifecycle of SteamOS Gaming Mode self-installation.
pub(super) enum SteamOsInstall {
    Unregistered,
    /// Hidden for the current session ("Not now").
    Deferred,
    /// Background installation worker is running; `was_registered` preserves prior state on error.
    Installing {
        rx: Receiver<Result<crate::steamos::InstallReport, String>>,
        was_registered: bool,
    },
    /// Already registered in Steam's `shortcuts.vdf`.
    Registered,
}

impl SteamOsInstall {
    pub(super) fn is_registered(&self) -> bool {
        matches!(
            self,
            SteamOsInstall::Registered
                | SteamOsInstall::Installing {
                    was_registered: true,
                    ..
                }
        )
    }

    pub(super) fn is_installing(&self) -> bool {
        matches!(self, SteamOsInstall::Installing { .. })
    }

    pub(super) fn is_deferred(&self) -> bool {
        matches!(self, SteamOsInstall::Deferred)
    }
}

/// SteamOS / Linux Gaming Mode self-installation state in the launcher UI.
pub(super) struct SteamOsState {
    /// True when running on SteamOS (or enabled in UI preview/unit tests).
    pub(super) on_steamos: bool,
    /// Self-installation lifecycle (`Unregistered`, `Deferred`, `Installing`, `Registered`).
    pub(super) install: SteamOsInstall,
    /// Background startup sync worker that refreshes an outdated `~/.local/share/peerparty`
    /// copy when a newer AppImage/binary is launched from outside the install directory.
    pub(super) syncing: Option<Receiver<Option<Result<String, String>>>>,
    /// Whether the Steam Gaming Mode card appears in Settings > General (Linux/SteamOS).
    pub(super) show_settings_card: bool,
}

impl SteamOsState {
    fn detect(live: bool, ctx: &egui::Context) -> Self {
        if !live {
            return SteamOsState {
                on_steamos: false,
                install: SteamOsInstall::Unregistered,
                syncing: None,
                show_settings_card: false,
            };
        }
        let on_steamos = crate::steamos::is_steamos();
        let registered = if cfg!(unix) {
            crate::steamos::is_registered()
        } else {
            false
        };
        let syncing = if cfg!(unix) {
            let (tx, rx) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let res = crate::steamos::sync_installed_self_if_needed();
                let _ = tx.send(res);
                ctx.request_repaint();
            });
            Some(rx)
        } else {
            None
        };
        SteamOsState {
            on_steamos,
            install: if registered {
                SteamOsInstall::Registered
            } else {
                SteamOsInstall::Unregistered
            },
            syncing,
            show_settings_card: cfg!(unix),
        }
    }
}

enum SaveCmd {
    Save(u64, Settings),
    SetBase(Settings),
}

/// Coalescing off-thread `ui.json` writer (mirroring `host/prefs_sync.rs`) so UI clicks,
/// sliders, and window resizes never block the egui thread on `ui.json.lock` or disk I/O.
struct SettingsSaver {
    tx: Option<std::sync::mpsc::Sender<SaveCmd>>,
    done: std::sync::mpsc::Receiver<(u64, Settings, Option<std::time::SystemTime>)>,
    sent_seq: u64,
    done_seq: u64,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SettingsSaver {
    fn start(initial_base: Settings, ctx: egui::Context) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<SaveCmd>();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("peerparty-ui-save".into())
            .spawn(move || {
                let mut base = initial_base;
                while let Ok(cmd) = rx.recv() {
                    let mut pending = match cmd {
                        SaveCmd::SetBase(new_base) => {
                            base = new_base;
                            None
                        }
                        SaveCmd::Save(seq, next) => Some((seq, next)),
                    };
                    while let Ok(newer) = rx.try_recv() {
                        match newer {
                            SaveCmd::SetBase(new_base) => {
                                base = new_base;
                            }
                            SaveCmd::Save(seq, next) => {
                                pending = Some((seq, next));
                            }
                        }
                    }
                    if let Some((seq, next)) = pending {
                        let saved = next.save_over(&base);
                        base = saved.clone();
                        let modified = store::Settings::modified();
                        let _ = done_tx.send((seq, saved, modified));
                        ctx.request_repaint();
                    }
                }
            })
            .ok();
        let tx = thread.is_some().then_some(tx);
        Self {
            tx,
            done: done_rx,
            sent_seq: 0,
            done_seq: 0,
            thread,
        }
    }

    fn set_base(&self, base: Settings) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SaveCmd::SetBase(base));
        }
    }

    fn save(&mut self, settings: Settings) -> bool {
        let next_seq = self.sent_seq.wrapping_add(1);
        if let Some(tx) = &self.tx
            && tx.send(SaveCmd::Save(next_seq, settings)).is_ok()
        {
            self.sent_seq = next_seq;
            return true;
        }
        false
    }

    fn in_flight(&self) -> bool {
        self.sent_seq != self.done_seq
    }

    fn poll_done(&mut self) -> Option<(Settings, Option<std::time::SystemTime>)> {
        let mut latest = None;
        while let Ok((seq, saved, modified)) = self.done.try_recv() {
            self.done_seq = seq;
            latest = Some((saved, modified));
        }
        latest
    }
}

impl Drop for SettingsSaver {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Tracks `ui.json` 3-way merge baseline, last-seen mtime, background saver, and reset undo.
struct SettingsSync {
    /// The settings as last loaded or saved here, for 3-way locked merging (`save_over`).
    base: Settings,
    /// When `ui.json` was last read or written here (the overlay changes it too).
    seen: Option<std::time::SystemTime>,
    saver: SettingsSaver,
    /// The settings "Reset to recommended" replaced, offered back until one of them
    /// changes again or the window closes.
    reset_undo: Option<store::Prefs>,
}

impl SettingsSync {
    fn new(base: Settings, ctx: egui::Context) -> Self {
        let saver = SettingsSaver::start(base.clone(), ctx);
        Self {
            base,
            seen: store::Settings::modified(),
            saver,
            reset_undo: None,
        }
    }
}

/// Active top-level view, Settings sub-tab, and slide/drawer transition timers.
struct ViewState {
    current: View,
    anim_at: Option<Instant>,
    slide_dir: f32,
    details_anim_at: Option<Instant>,
    /// Settings' open section.
    settings_tab: settings::Tab,
    settings_tab_anim_at: Option<Instant>,
    settings_tab_slide_dir: f32,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            current: View::Library,
            anim_at: None,
            slide_dir: 0.0,
            details_anim_at: None,
            settings_tab: settings::Tab::General,
            settings_tab_anim_at: None,
            settings_tab_slide_dir: 0.0,
        }
    }
}

/// Active modal dialogs and transient snackbar/toast overlays.
#[derive(Default)]
struct ModalState {
    snack: Option<Snack>,
    /// The first-run setup, while it shows.
    welcome: Option<welcome::Welcome>,
    /// The visual Input Stage modal for split-screen devices, while open.
    input_stage: Option<input_stage::InputStage>,
    /// Pending confirmation to close the current live session and launch another game.
    pending_switch_game: Option<SwitchGameRequest>,
}

/// In-memory post-run diagnostic results and background diagnostic receivers.
#[derive(Default)]
struct DiagState {
    /// In-memory post-run diagnostic results keyed by `store::key_of(&g.exe)`.
    results: HashMap<String, crate::diagnostics::RunDiagnosis>,
    /// Background post-run diagnostic jobs awaiting completion.
    pending: Vec<PendingDiag>,
}

/// Unified GPU Shell & embedded live-session launch and deferred-scan coordination.
struct ShellState {
    /// True inside the native Unified GPU Shell: split-screen launches run in-process
    /// rather than spawning a separate window/process.
    inprocess_split_enabled: bool,
    /// Queued in-process split-screen launch `(key, name, cli_args, players)` picked up by
    /// the Unified GPU Shell loop after cover art has been evicted.
    pending_inprocess_split: Option<(String, String, Vec<String>, u8)>,
    /// True while this `App` is embedded inside a live in-game `ShellUi` session.
    embedded_live_session: bool,
    /// Whether `lib` has already kicked off a disk scan (embedded CLI launches defer it
    /// until the user actually opens the Library tab).
    library_scan_started: bool,
}

impl ShellState {
    fn new(scan: bool) -> Self {
        Self {
            inprocess_split_enabled: false,
            pending_inprocess_split: None,
            embedded_live_session: false,
            library_scan_started: scan,
        }
    }
}

/// Window placement debounce, custom Win32 chrome, couch/Gamescope scaling, and suspend tracking.
struct WindowState {
    /// The window's new place and since when it's been there, saved once it settles
    /// (not on every step of a drag).
    settling: Option<(store::WindowPlace, Instant)>,
    /// True when hosted inside `shell_win`'s borderless custom-chrome window (not couch fullscreen).
    custom_chrome: bool,
    /// Current OS maximized state (for custom title-bar Maximize/Restore glyph & toggle).
    maximized: bool,
    /// Empty top-bar spacer rect (logical points) exposed to `shell_win` for native `HTCAPTION` drag.
    #[cfg(windows)]
    titlebar_drag_rect: Option<Rect>,
    /// True when running in Linux / SteamOS couch fullscreen mode (drives dynamic dock/undock zoom).
    #[cfg(not(windows))]
    couch_mode: bool,
    /// Last physical viewport width (pixels) used to compute couch zoom.
    #[cfg(not(windows))]
    last_couch_phys_w: u32,
    /// Last physical viewport height (pixels) used to compute couch zoom.
    #[cfg(not(windows))]
    last_couch_phys_h: u32,
    /// Last observed `native_pixels_per_point * 1000` used to cancel native DPI double-scaling.
    #[cfg(not(windows))]
    last_couch_native_milli: u32,
    /// Last applied couch zoom factor (avoids redundant `set_zoom_factor` calls).
    #[cfg(not(windows))]
    last_couch_zoom: f32,
    /// True while the Gamescope launcher window is hidden so a child session owns the screen.
    #[cfg(unix)]
    hidden_for_session: bool,
    /// Last observed Linux kernel suspend offset (`CLOCK_BOOTTIME - CLOCK_MONOTONIC`)
    /// so waking a Steam Deck from sleep forces a Gamescope viewport zoom resync.
    #[cfg(target_os = "linux")]
    last_suspend_secs: u64,
}

impl WindowState {
    fn new() -> Self {
        Self {
            settling: None,
            custom_chrome: false,
            maximized: false,
            #[cfg(windows)]
            titlebar_drag_rect: None,
            #[cfg(not(windows))]
            couch_mode: false,
            #[cfg(not(windows))]
            last_couch_phys_w: 0,
            #[cfg(not(windows))]
            last_couch_phys_h: 0,
            #[cfg(not(windows))]
            last_couch_native_milli: 0,
            #[cfg(not(windows))]
            last_couch_zoom: 1.0,
            #[cfg(unix)]
            hidden_for_session: false,
            #[cfg(target_os = "linux")]
            last_suspend_secs: crate::backend::linux::pads::suspend_secs(),
        }
    }

    #[cfg(not(windows))]
    fn invalidate_couch_zoom(&mut self) {
        self.last_couch_phys_w = 0;
        self.last_couch_phys_h = 0;
        self.last_couch_native_milli = 0;
    }
}

pub(crate) struct App {
    ctx: egui::Context,
    settings: Settings,
    settings_sync: SettingsSync,
    lib: LibraryState,
    sessions: SessionManager,
    icons: IconLoader,
    nav: InputNav,
    checks: SystemChecks,
    views: ViewState,
    modals: ModalState,
    /// Play together's state (the code being typed, the blocked players).
    together: together::State,
    /// The Saves card's state.
    saves_view: saves::SavesView,
    diag: DiagState,
    shell: ShellState,
    window: WindowState,
    /// SteamOS / Linux Gaming Mode self-installation prompt and Settings card state.
    pub(super) steamos: SteamOsState,
}

/// The window's place to remember now, from its viewport: None while minimized,
/// fullscreen, or not yet known. Maximized, it keeps the place it had before (`saved`),
/// to go back to.
fn window_place(
    saved: Option<store::WindowPlace>,
    info: &egui::ViewportInfo,
) -> Option<store::WindowPlace> {
    if info.minimized == Some(true) || info.fullscreen == Some(true) {
        return None;
    }
    let outer = info.outer_rect?;
    let dpi = info
        .native_pixels_per_point
        .filter(|&s| s.is_finite() && s > 0.0)
        .map(|s| ((s * 96.0).round() as u32).clamp(48, 576));
    if info.maximized == Some(true) {
        let before = saved.unwrap_or(store::WindowPlace {
            x: outer.min.x,
            y: outer.min.y,
            w: DEFAULT_WINDOW_SIZE[0],
            h: DEFAULT_WINDOW_SIZE[1],
            maximized: false,
            dpi,
        });
        return Some(store::WindowPlace {
            maximized: true,
            ..before
        });
    }
    let inner = info.inner_rect?;
    Some(store::WindowPlace {
        x: outer.min.x.round(),
        y: outer.min.y.round(),
        w: inner.width().round(),
        h: inner.height().round(),
        maximized: false,
        dpi,
    })
}

impl App {
    /// Saves where the window is once it has stayed there a moment.
    fn remember_window(&mut self, ctx: &egui::Context) {
        #[cfg(not(windows))]
        if self.window.couch_mode {
            self.window.settling = None;
            return;
        }
        let Some(now) = ctx.input(|i| window_place(self.settings.window, i.viewport())) else {
            self.window.settling = None;
            return;
        };
        if Some(now) == self.settings.window {
            self.window.settling = None;
            return;
        }
        match self.window.settling {
            Some((place, since))
                if place == now && since.elapsed() >= Duration::from_millis(600) =>
            {
                self.window.settling = None;
                self.settings.window = Some(now);
                self.save_settings();
            }
            Some((place, _)) if place == now => {
                ctx.request_repaint_after(Duration::from_millis(200))
            }
            _ => {
                self.window.settling = Some((now, Instant::now()));
                ctx.request_repaint_after(Duration::from_millis(700));
            }
        }
    }

    fn new(ctx: egui::Context, settings: Settings) -> App {
        Self::with(ctx, settings, true)
    }

    /// The window's state; `scan` looks for installed games (tests show their own).
    fn with(ctx: egui::Context, settings: Settings, scan: bool) -> App {
        let welcome = (!settings.onboarded).then(|| welcome::Welcome::new(&settings.prefs));
        let lib = LibraryState::new(&ctx, settings.folders.clone(), scan);
        let steamos = SteamOsState::detect(scan, &ctx);
        let settings_sync = SettingsSync::new(settings.clone(), ctx.clone());
        let mut app = App {
            nav: InputNav::start(ctx.clone()),
            icons: IconLoader::start(ctx.clone()),
            sessions: SessionManager::new(),
            checks: SystemChecks::new(scan),
            lib,
            ctx,
            settings,
            settings_sync,
            views: ViewState::default(),
            modals: ModalState {
                welcome,
                ..ModalState::default()
            },
            together: together::State::default(),
            saves_view: saves::SavesView::default(),
            diag: DiagState::default(),
            shell: ShellState::new(scan),
            window: WindowState::new(),
            steamos,
        };
        app.rebuild();
        app
    }

    pub(super) fn show_steamos_prompt(&self) -> bool {
        if self.shell.embedded_live_session
            || self.modals.welcome.is_some()
            || self.steamos.install.is_deferred()
        {
            return false;
        }
        if self.steamos.install.is_installing() {
            return true;
        }
        let dismissed = crate::steamos::is_prompt_dismissed(
            self.settings.steamos_prompt_dismissed,
            self.settings.steamos_prompt_dismissed_version.as_deref(),
            &crate::steamos::current_build_id(),
        );
        crate::steamos::prompt_decision(
            self.steamos.on_steamos,
            self.steamos.install.is_registered(),
            dismissed,
        ) == crate::steamos::PromptDecision::Show
    }

    pub(super) fn start_steamos_install(&mut self) {
        if self.steamos.install.is_installing() {
            return;
        }
        let was_registered = self.steamos.install.is_registered();
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        self.steamos.install = SteamOsInstall::Installing { rx, was_registered };
        std::thread::spawn(move || {
            let res = crate::steamos::install_self();
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }

    pub(super) fn poll_steamos_install(&mut self) {
        if let Some(rx) = &self.steamos.syncing {
            match rx.try_recv() {
                Ok(Some(Ok(version))) => {
                    self.steamos.syncing = None;
                    self.say(t!("steamos.auto_updated", version = version), true);
                }
                Ok(Some(Err(err))) => {
                    self.steamos.syncing = None;
                    eprintln!("peerparty: steamos auto-sync failed: {err}");
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.steamos.syncing = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let SteamOsInstall::Installing { rx, was_registered } = &self.steamos.install else {
            return;
        };
        let was_registered = *was_registered;
        match rx.try_recv() {
            Ok(Ok(report)) => {
                self.steamos.install = SteamOsInstall::Registered;
                if self.settings.steamos_prompt_dismissed
                    || self.settings.steamos_prompt_dismissed_version.is_some()
                {
                    self.settings.steamos_prompt_dismissed = false;
                    self.settings.steamos_prompt_dismissed_version = None;
                    self.save_settings();
                }
                if report.profiles_updated > 0 {
                    self.say(t!("steamos.installed_steam"), true);
                } else {
                    self.say(t!("steamos.installed_desktop"), true);
                }
            }
            Ok(Err(err)) => {
                self.steamos.install = if was_registered {
                    SteamOsInstall::Registered
                } else {
                    SteamOsInstall::Unregistered
                };
                self.say(t!("steamos.install_failed", error = err), false);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.steamos.install = if was_registered {
                    SteamOsInstall::Registered
                } else {
                    SteamOsInstall::Unregistered
                };
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}
