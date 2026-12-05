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

pub mod fx;
mod game;
pub mod icons;
pub(crate) mod input_stage;
mod library;
mod lnk;
pub(crate) mod covers;
pub mod mainexe;
mod pattern;
mod padgate;
mod pads;
pub mod scan;
pub mod settings;
pub mod shared;
pub(crate) mod shell_chrome;
#[cfg(windows)]
pub(crate) mod shell_win;
mod saves;
pub mod store;
pub mod theme;
mod together;
mod updates;
mod welcome;
pub(crate) mod widgets;

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Key, Margin, Pos2, Rect, Sense, TextureHandle, TextureOptions, pos2, vec2};

use crate::firewall;
use crate::host::pad;
use crate::platform;
use crate::t;
use icons::{Glyph, Icon};
use scan::{Found, Game, Source};
use store::{GameOptions, Settings};
use theme::{ACCENT, SIDEBAR, TEXT, TEXT2};

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(windows)]
pub fn run(after_update: bool, moved: bool) -> Result<(), String> {
    shell_win::run(after_update, moved)
}

#[cfg(not(windows))]
fn want_couch_fullscreen() -> bool {
    if let Ok(v) = std::env::var("PEERPARTY_COUCH") {
        let t = v.trim();
        if t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes") || t.eq_ignore_ascii_case("on") {
            return true;
        }
        if t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("no") || t.eq_ignore_ascii_case("off") {
            return false;
        }
    }
    std::env::var_os("SteamDeck").is_some_and(|v| v == "1")
        || std::env::var_os("SteamGamepadUI").is_some_and(|v| v == "1")
        || std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
}

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(not(windows))]
pub fn run(after_update: bool, moved: bool) -> Result<(), String> {
    if !platform::first_launcher(after_update) {
        return Ok(());
    }
    let settings = Settings::load();
    crate::i18n::set(&settings.prefs.language);
    theme::set_effects(settings.prefs.effects);
    let couch = want_couch_fullscreen();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("PeerParty")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([900.0, 560.0])
        .with_icon(window_icon());
    let mut centered = true;
    if couch {
        viewport = viewport.with_fullscreen(true).with_decorations(false);
    } else if let Some(w) = settings.window {
        viewport = viewport.with_inner_size([w.w.max(900.0), w.h.max(560.0)]).with_maximized(w.maximized);
        // Its title bar has to be reachable: a monitor it was on may be gone.
        if platform::on_screen(w.x + w.w / 2.0, w.y + 12.0) {
            viewport = viewport.with_position([w.x, w.y]);
            centered = false;
        } else {
            eprintln!("peerparty: window: its last place ({}, {}) isn't on a screen now: centred", w.x, w.y);
        }
    }
    let options = eframe::NativeOptions { viewport, centered, ..Default::default() };
    eframe::run_native(
        "peerparty",
        options,
        Box::new(move |cc| {
            covers::install(&cc.egui_ctx);
            theme::install_fonts(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx);
            let mut app = App::new(cc.egui_ctx.clone(), settings);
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
    egui::IconData { rgba: crate::icon_art::icon_rgba(n), width: n as u32, height: n as u32 }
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
}

/// A short message at the bottom of the window.
struct Snack {
    text: String,
    ok: bool,
    at: Instant,
}

impl Snack {
    /// How long it shows. A problem stays until it's dismissed (or another snack takes
    /// its place): some are instructions to follow, like the firewall fix's.
    fn lasts(&self) -> Option<Duration> {
        self.ok.then_some(Duration::from_secs(5))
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
    /// The top bar's controls this frame: down from one goes back to the grid.
    top_bar_ids: HashSet<egui::Id>,
    /// The programs in a game's folder (its key, `mainexe::programs`), read when its
    /// panel's program list opens.
    programs: Option<(String, Vec<PathBuf>)>,
    /// Non-tool `.exe` files in a scanned game's root folder (its key, `mainexe::root_programs`),
    /// cached while its panel is open so a subfolder pick can offer a subtle root-folder hint.
    root_exes: Option<(String, Vec<PathBuf>)>,
}

impl LibraryState {
    fn new(ctx: &egui::Context, folders: Vec<PathBuf>, scan: bool) -> LibraryState {
        let (found_tx, found_rx) = channel();
        if scan {
            start_scan(ctx, folders, found_tx);
        }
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
            top_bar_ids: HashSet::new(),
            programs: None,
            root_exes: None,
        };
        lib.reload_recent();
        if !lib.recent.is_empty() {
            lib.category = Category::Recent;
        }
        lib
    }

    fn reload_recent(&mut self) {
        self.recent = store::recent().into_iter().map(|r| (store::key_of(&r.exe), r.when)).collect();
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
            if r.exe.is_file() && !picked.contains_key(&key) && owner(&out, &key).is_none() && seen.insert(key) {
                out.push(scan::loose(&r.exe, Source::Added));
            }
        }
        out.sort_by_key(|g| g.name.to_lowercase());
        let mut recent: HashMap<String, u64> = HashMap::new();
        for r in launches {
            let key = store::key_of(&r.exe);
            let game = if out.iter().any(|g| store::key_of(&g.exe) == key) { Some(key.clone()) } else { None };
            let game = game.or_else(|| picked.get(&key).cloned()).or_else(|| owner(&out, &key)).unwrap_or(key);
            let when = recent.entry(game).or_insert(r.when);
            *when = (*when).max(r.when);
        }
        self.recent = recent;
        self.entries = out;
    }

    fn rescan(&mut self, ctx: &egui::Context, settings: &Settings) {
        let (tx, rx) = channel();
        self.found_rx = rx;
        self.rescanned = Some(Vec::new());
        self.scanning = true;
        self.root_exes = None;
        start_scan(ctx, settings.folders.clone(), tx);
        self.reload_recent();
        self.rebuild(settings);
    }

    /// True once a scan has finished.
    fn poll_scan(&mut self, settings: &Settings) -> bool {
        let mut changed = false;
        let mut done = false;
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
        done
    }

    fn game(&self, key: &str) -> Option<&Game> {
        self.entries.iter().find(|g| store::key_of(&g.exe) == key)
    }
}

/// The key of the library game in `games` whose folder holds the program `exe_key` (a
/// `key_of`), the innermost such folder. A game added by hand owns no folder: its folder
/// is only where its program happens to be.
fn owner(games: &[Game], exe_key: &str) -> Option<String> {
    let exe = Path::new(exe_key);
    games
        .iter()
        .filter(|g| g.source != Source::Added && !g.dir.as_os_str().is_empty() && store::key_of(&g.exe) != exe_key)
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
    let mut stale: Vec<String> = settings.games.keys().filter(|k| !keys.contains(*k)).cloned().collect();
    stale.sort();
    for old in stale {
        let Some(new) = owner(games, &old) else { continue };
        if settings.games.contains_key(&new) {
            continue;
        }
        let Some(mut o) = settings.games.remove(&old) else { continue };
        // Picked by hand in place of the one found then: now it's the one found.
        o.exe = o.exe.filter(|e| store::key_of(e) != new);
        eprintln!("peerparty: library: {old}: its options now belong to {new}, the program found for its game");
        settings.games.insert(new, o);
        moved = true;
    }
    let stale: Vec<String> = settings.hidden.iter().filter(|k| !keys.contains(*k)).cloned().collect();
    for old in stale {
        let Some(new) = owner(games, &old) else { continue };
        settings.hidden.retain(|h| *h != old);
        if !settings.hidden.contains(&new) {
            eprintln!("peerparty: library: {old}: hidden, so {new} (the program found for its game) is too");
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
        if self.search.trim().is_empty() || self.category == Category::Hidden { self.category } else { Category::All }
    }

    /// Picks a filter. A search goes on in All and Hidden; any other filter clears it,
    /// since while it's there the grid would show All instead.
    fn pick_category(&mut self, c: Category) {
        if !matches!(c, Category::All | Category::Hidden) {
            self.search.clear();
        }
        self.category = c;
    }
}

/// Running game sessions, queued second copies, and per-start save-copy toggles.
struct SessionManager {
    sessions: Vec<Session>,
    next_session: u64,
    ended_tx: Sender<(u64, Option<i32>)>,
    ended_rx: Receiver<(u64, Option<i32>)>,
    pending: Vec<PendingStart>,
    /// Close all on the Now playing card asked first: Close all again closes everything.
    confirm_close: bool,
    confirm_close_focus: bool,
    peerparty: PathBuf,
    /// The Play button's spark: when it was pressed, and a seed for its arcs.
    spark: Option<(Instant, u64)>,
    /// In background mode (a game runs, the window is behind it).
    background: bool,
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
            confirm_close: false,
            confirm_close_focus: false,
            peerparty,
            spark: None,
            background: false,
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
    fn spawn(&mut self, ctx: &egui::Context, key: &str, name: &str, args: Vec<String>, player: u8, split_players: u8) -> Result<(), std::io::Error> {
        let mut cmd = Command::new(&self.peerparty);
        cmd.arg("--why").args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = platform::quiet(&mut cmd).spawn()?;
        let pid = child.id();
        let id = self.next_session;
        self.next_session += 1;
        let stderr = Arc::new(Mutex::new(String::new()));
        let pipe = child.stderr.take();
        let sink = stderr.clone();
        let tx = self.ended_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if let Some(mut pipe) = pipe {
                let mut buf = String::new();
                let _ = pipe.read_to_string(&mut buf);
                sink.lock().unwrap().push_str(&buf);
            }
            let code = child.wait().ok().and_then(|s| s.code());
            let _ = tx.send((id, code));
            ctx.request_repaint();
        });
        self.sessions.push(Session { id, key: key.into(), name: name.into(), player, split_players, started: Instant::now(), stderr, pid });
        Ok(())
    }

    /// Close all on the Now playing card: returns how many running copies were asked to close.
    fn close_all(&mut self) -> usize {
        self.pending.clear();
        let mut asked = 0;
        for s in &self.sessions {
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
        IconLoader { tx, rx, icons: HashMap::new(), glows: HashMap::new() }
    }

    fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut any = false;
        while let Ok(done) = self.rx.try_recv() {
            any = true;
            let slot = match done.icon {
                Some(rgba) => {
                    let img = egui::ColorImage::from_rgba_unmultiplied([rgba.width, rgba.height], &rgba.pixels);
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
        self.glows.get(key).copied().unwrap_or_else(|| theme::mix(theme::tint_for(&g.name), Color32::WHITE, 0.35))
    }
}

/// Controller & keyboard navigation state.
struct InputNav {
    /// Controllers, for picking a game from the couch.
    pads: pads::PadThread,
    /// Which presses count (only while this window is in front).
    pad_gate: padgate::PadGate,
    repeat: shared::RepeatTimer,
    /// Controller presses for the game grid, from the input hook.
    pad_fire: u32,
    /// The controller was the last thing used (its hints show).
    pad_mode: bool,
    /// The first control of the page just opened takes the focus (controller, keyboard).
    focus_first: bool,
    /// The game panel's Play button takes the focus.
    focus_play: bool,
    /// Returns focus to `Configure…` in the game drawer after closing `InputStage`.
    focus_configure: bool,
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
            pad_fire: 0,
            pad_mode: false,
            focus_first: false,
            focus_play: false,
            focus_configure: false,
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
    /// The newer version already announced.
    update_told: Option<String>,
    /// Tracks whether an async update check/wait was running on the previous embedded step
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
            update_told: None,
            update_was_busy: false,
        }
    }
}

/// A game launch requested from the embedded in-game Library tab that should close the
/// current split-screen session and launch the newly selected game cleanly.
#[derive(Clone, Debug)]
pub(crate) struct SwitchGameRequest {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub key: String,
    pub name: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub args: Vec<String>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub split_players: u8,
}

/// Outcome returned by `App::draw_library_embedded` each frame inside `ShellUi`.
#[derive(Default)]
pub(crate) struct EmbeddedLibraryOutcome {
    pub resume: bool,
    pub close_session: bool,
    pub switch_game: Option<SwitchGameRequest>,
}

pub(crate) struct App {
    ctx: egui::Context,
    settings: Settings,
    /// The settings as last loaded or saved here, for 3-way locked merging (`save_over`).
    settings_base: Settings,
    /// When ui.json was last read or written here (the overlay changes it too).
    settings_seen: Option<std::time::SystemTime>,
    lib: LibraryState,
    sessions: SessionManager,
    icons: IconLoader,
    nav: InputNav,
    checks: SystemChecks,
    view: View,
    view_anim_at: Option<Instant>,
    view_slide_dir: f32,
    details_anim_at: Option<Instant>,
    snack: Option<Snack>,
    /// The settings "Reset to recommended" replaced, offered back until one of them
    /// changes again or the window closes.
    reset_undo: Option<store::Prefs>,
    /// The first-run setup, while it shows.
    welcome: Option<welcome::Welcome>,
    /// The visual Input Stage modal for split-screen devices, while open.
    input_stage: Option<input_stage::InputStage>,
    /// Play together's state (the code being typed, the blocked players).
    together: together::State,
    /// Settings' open section.
    settings_tab: settings::Tab,
    settings_tab_anim_at: Option<Instant>,
    settings_tab_slide_dir: f32,
    /// The Saves card's state.
    saves_view: saves::SavesView,
    /// The window's new place and since when it's been there, saved once it settles
    /// (not on every step of a drag).
    window_settling: Option<(store::WindowPlace, Instant)>,
    /// True inside the native Unified GPU Shell: split-screen launches run in-process
    /// rather than spawning a separate window/process.
    inprocess_split_enabled: bool,
    /// Queued in-process split-screen launch `(key, name, cli_args, players)` picked up by
    /// the Unified GPU Shell loop after cover art has been evicted.
    pending_inprocess_split: Option<(String, String, Vec<String>, u8)>,
    /// True when hosted inside `shell_win`'s borderless custom-chrome window (not couch fullscreen).
    custom_chrome: bool,
    /// Current OS maximized state (for custom title-bar Maximize/Restore glyph & toggle).
    window_maximized: bool,
    /// True while this `App` is embedded inside a live in-game `ShellUi` session.
    embedded_live_session: bool,
    /// Whether `lib` has already kicked off a disk scan (embedded CLI launches defer it
    /// until the user actually opens the Library tab).
    library_scan_started: bool,
    /// Pending confirmation to close the current live session and launch another game.
    pending_switch_game: Option<SwitchGameRequest>,
    /// Empty top-bar spacer rect (logical points) exposed to `shell_win` for native `HTCAPTION` drag.
    #[cfg(windows)]
    titlebar_drag_rect: Option<Rect>,
}

/// The window's place to remember now, from its viewport: None while minimized or not
/// yet known. Maximized, it keeps the place it had before (`saved`), to go back to.
fn window_place(saved: Option<store::WindowPlace>, info: &egui::ViewportInfo) -> Option<store::WindowPlace> {
    if info.minimized == Some(true) {
        return None;
    }
    let outer = info.outer_rect?;
    if info.maximized == Some(true) {
        let before = saved.unwrap_or(store::WindowPlace { x: outer.min.x, y: outer.min.y, w: 1280.0, h: 800.0, maximized: false });
        return Some(store::WindowPlace { maximized: true, ..before });
    }
    let inner = info.inner_rect?;
    Some(store::WindowPlace { x: outer.min.x.round(), y: outer.min.y.round(), w: inner.width().round(), h: inner.height().round(), maximized: false })
}

impl App {
    /// Saves where the window is once it has stayed there a moment.
    fn remember_window(&mut self, ctx: &egui::Context) {
        let Some(now) = ctx.input(|i| window_place(self.settings.window, i.viewport())) else { return };
        if Some(now) == self.settings.window {
            self.window_settling = None;
            return;
        }
        match self.window_settling {
            Some((place, since)) if place == now && since.elapsed() >= Duration::from_millis(600) => {
                self.window_settling = None;
                self.settings.window = Some(now);
                self.save_settings();
            }
            Some((place, _)) if place == now => ctx.request_repaint_after(Duration::from_millis(200)),
            _ => {
                self.window_settling = Some((now, Instant::now()));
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
        let settings_base = settings.clone();
        let mut app = App {
            nav: InputNav::start(ctx.clone()),
            icons: IconLoader::start(ctx.clone()),
            sessions: SessionManager::new(),
            checks: SystemChecks::new(scan),
            lib,
            ctx,
            settings,
            settings_base,
            settings_seen: store::Settings::modified(),
            view: View::Library,
            view_anim_at: None,
            view_slide_dir: 0.0,
            details_anim_at: None,
            snack: None,
            reset_undo: None,
            welcome,
            input_stage: None,
            together: together::State::default(),
            settings_tab: settings::Tab::General,
            settings_tab_anim_at: None,
            settings_tab_slide_dir: 0.0,
            saves_view: saves::SavesView::default(),
            window_settling: None,
            inprocess_split_enabled: false,
            pending_inprocess_split: None,
            custom_chrome: false,
            window_maximized: false,
            embedded_live_session: false,
            library_scan_started: scan,
            pending_switch_game: None,
            #[cfg(windows)]
            titlebar_drag_rect: None,
        };
        app.rebuild();
        app
    }

    /// Creates a lightweight embedded `App` for CLI-launched split-screen sessions (skips the
    /// welcome modal and defers library disk scanning until the user opens the Library tab).
    pub(crate) fn new_embedded(ctx: egui::Context) -> App {
        let settings = Settings::load();
        let mut app = Self::with(ctx, settings, false);
        app.welcome = None;
        app.embedded_live_session = true;
        app.library_scan_started = false;
        app
    }

    /// Rebinds this `App` to `ShellUi`'s `egui::Context` when entering an in-game session.
    pub(crate) fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool) {
        self.ctx = ctx;
        self.icons.icons.clear();
        // Pause launcher's PadThread while SessionHost's InputHub owns controller polling.
        self.nav.pads.set_front(false);
        self.embedded_live_session = live_session;
        self.pending_switch_game = None;
        self.nav.focus_configure = false;
        let loaded = Settings::load();
        if !loaded.unread {
            self.settings = loaded.clone();
            self.settings_base = loaded;
            self.settings_seen = store::Settings::modified();
        }
        self.lib.reload_recent();
        self.lib.rebuild(&self.settings);
    }

    /// True if an embedded modal (such as Input Stage) or Switch Game confirmation is open.
    pub(crate) fn has_embedded_modal(&self) -> bool {
        self.input_stage.is_some() || self.pending_switch_game.is_some()
    }

    /// True if any full-window modal dialog (welcome, Input Stage, Switch Game) is open.
    #[cfg(windows)]
    pub(crate) fn has_modal(&self) -> bool {
        self.welcome.is_some() || self.has_embedded_modal()
    }

    /// Logical-point rect of the empty middle top-bar spacer for native Win32 `HTCAPTION` hit-testing.
    #[cfg(windows)]
    pub(crate) fn titlebar_drag_rect(&self) -> Option<Rect> {
        self.titlebar_drag_rect
    }

    /// Closes an active embedded modal on Esc/B; returns true if one was handled.
    pub(crate) fn dismiss_embedded_modal(&mut self) -> bool {
        if let Some(stage) = self.input_stage.as_mut() {
            if !stage.is_closing() && stage.dismiss_step() {
                if theme::effects() {
                    stage.begin_close();
                } else {
                    self.input_stage = None;
                    self.nav.focus_configure = true;
                }
            }
            return true;
        }
        if self.pending_switch_game.take().is_some() {
            return true;
        }
        false
    }

    /// Requests keyboard focus on the Library search input (e.g. on `Ctrl+F` inside `ShellUi`).
    pub(crate) fn focus_library_search(&mut self) {
        self.lib.focus_search = true;
    }

    /// Triggers a library rescan when not already scanning (e.g. on `F5` / `Ctrl+R` inside `ShellUi`).
    pub(crate) fn rescan_embedded(&mut self) {
        if !self.lib.scanning {
            self.rescan();
        }
    }

    /// Detaches from an in-game session so the `App` can cleanly return to the desktop shell.
    pub(crate) fn detach_embedded(&mut self) {
        self.embedded_live_session = false;
        self.pending_switch_game = None;
        self.nav.focus_configure = false;
        self.icons.icons.clear();
    }

    /// Evicts cached game icon textures (paired with `ctx.forget_all_images()`).
    pub(crate) fn clear_cached_textures(&mut self) {
        self.icons.icons.clear();
    }

    /// Advances background scan/icon/update/firewall/snackbar state while embedded in `ShellUi`.
    /// Returns `true` when any embedded state changed or an active animation/spinner needs a redraw.
    pub(crate) fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
        let before_entries = self.lib.entries.len();
        let before_scanning = self.lib.scanning;
        let before_snack = self.snack.as_ref().map(|s| s.at);
        let done = self.lib.poll_scan(&self.settings);
        if done {
            self.rekey_moved_games();
        }
        let icons_arrived = self.icons.poll(ctx);
        self.updates_tick(ctx);
        self.tick();
        let update_busy = crate::update::busy();
        let update_changed = update_busy || self.checks.update_was_busy;
        self.checks.update_was_busy = update_busy;
        let steam_id_pending = self.checks.steam_ids.values().any(|s| matches!(s, SteamIdState::Checking(_) | SteamIdState::Ready { recheck: Some(_), .. }));
        let after_snack = self.snack.as_ref().map(|s| s.at);
        done
            || icons_arrived
            || update_changed
            || steam_id_pending
            || self.saves_view.is_loading()
            || self.settings_tab_anim_at.is_some()
            || self.details_anim_at.is_some()
            || self.lib.entries.len() != before_entries
            || self.lib.scanning != before_scanning
            || self.lib.scanning
            || after_snack != before_snack
            || self.snack.is_some()
            || self.input_stage.is_some()
            || self.checks.fixing.is_some()
            || self.checks.inviting.is_some()
            || self.nav.recording.is_some()
            || self.nav.binding_input.is_some()
    }

    /// Number of games currently in the library (for the top-bar badge).
    pub(crate) fn library_count(&self) -> usize {
        self.lib.entries.len()
    }

    /// Current user overlay UI scale factor (`0.75..=1.5`), shared between `shell_win`'s
    /// launching bridge and `ShellUi` so text and chrome never rescale on handoff.
    #[cfg(windows)]
    pub(crate) fn overlay_scale(&self) -> f32 {
        self.settings.prefs.overlay_scale
    }

    /// Syncs preference changes initiated by `SessionHost` (e.g. room code or toggles) into `App`.
    pub(crate) fn sync_prefs_from_host(&mut self, prefs: &store::Prefs) {
        if self.settings.prefs != *prefs {
            self.settings.prefs = prefs.clone();
            self.settings_base.prefs = prefs.clone();
            self.settings_seen = store::Settings::modified();
        }
    }

    /// Queues a game switch requested from the in-game Library so the desktop shell launches it
    /// with full 1P, 2P non-split, or split-screen handling after the previous session exits.
    #[cfg(windows)]
    pub(crate) fn queue_inprocess_switch(&mut self, req: SwitchGameRequest) {
        self.lib.selected = Some(req.key.clone());
        self.play(&req.key);
    }

    /// Draws the complete PeerParty Library (grid, covers, search, categories, game detail
    /// drawer, Input Stage modal, Saves, and Switch Game confirmation) inside `ShellUi`.
    pub(crate) fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        live_players: usize,
        live_fps: f32,
        confirm_close: &mut bool,
    ) -> EmbeddedLibraryOutcome {
        if !self.library_scan_started {
            self.library_scan_started = true;
            self.lib.rescan(ui.ctx(), &self.settings);
        }
        let mut outcome = EmbeddedLibraryOutcome::default();
        let ctx = ui.ctx().clone();

        // Compact "Now Playing" live session strip at the top of the embedded Library.
        let live_out = egui::Frame::new()
            .fill(theme::CARD)
            .stroke(egui::Stroke::new(1.0, theme::line()))
            .corner_radius(egui::CornerRadius::same(theme::R_MD))
            .inner_margin(Margin::symmetric(14, 9))
            .show(ui, |ui| {
                widgets::action_row(
                    ui,
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if shell_chrome::resume_button(ui, t!("shell.return_to_game")).clicked() {
                            outcome.resume = true;
                        }
                        let close_lbl = if *confirm_close { t!("shell.confirm_close_all") } else { t!("shell.close_session") };
                        let mut armed_now = false;
                        if shell_chrome::danger_button(ui, close_lbl, *confirm_close) {
                            if *confirm_close {
                                outcome.close_session = true;
                                *confirm_close = false;
                            } else {
                                *confirm_close = true;
                                armed_now = widgets::nav_mode();
                            }
                        }
                        if *confirm_close {
                            let cancel = shell_chrome::pill_button_resp(ui, t!("common.cancel"), false);
                            if armed_now {
                                cancel.request_focus();
                            }
                            if cancel.clicked() {
                                *confirm_close = false;
                            }
                        }
                    },
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let (dr, _) = ui.allocate_exact_size(vec2(12.0, 14.0), Sense::hover());
                        fx::dot(ui.painter(), dr.center(), 4.2, theme::GOOD);
                        let stat = if live_fps >= 1.0 {
                            format!("{live_players}P · {:.0} FPS", live_fps)
                        } else {
                            format!("{live_players}P")
                        };
                        shell_chrome::status_pill(ui, &stat, Some(theme::GOOD), false);
                        let title = if live_game_name.is_empty() { t!("shell.live_session") } else { live_game_name };
                        ui.add(egui::Label::new(egui::RichText::new(t!("shell.is_live", game = title)).font(theme::strong(13.5)).color(TEXT)).truncate());
                    },
                );
            });
        let lr = live_out.response.rect;
        let lhi = Rect::from_min_size(lr.min + vec2(theme::R_MD as f32, 1.0), vec2((lr.width() - 2.0 * theme::R_MD as f32).max(0.0), 1.0));
        ui.painter().rect_filled(lhi, 0.5, Color32::from_white_alpha(20));

        // Inline Switch Game confirmation bar when the player clicked Play on another game.
        if let Some(req) = self.pending_switch_game.clone() {
            ui.add_space(8.0);
            let sw_out = egui::Frame::new()
                .fill(ACCENT.gamma_multiply(0.14))
                .stroke(egui::Stroke::new(1.2, ACCENT.gamma_multiply(0.65)))
                .corner_radius(egui::CornerRadius::same(theme::R_MD))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    widgets::action_row(
                        ui,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if shell_chrome::pill_button(ui, t!("common.cancel"), false) {
                                self.pending_switch_game = None;
                            }
                            if shell_chrome::resume_button(ui, t!("shell.switch_game")).clicked() {
                                outcome.switch_game = self.pending_switch_game.take();
                            }
                        },
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(t!("shell.switch_confirm", next = req.name, current = live_game_name))
                                        .font(theme::strong(13.0))
                                        .color(TEXT),
                                )
                                .wrap(),
                            );
                        },
                    );
                });
            let sr = sw_out.response.rect;
            let shi = Rect::from_min_size(sr.min + vec2(theme::R_MD as f32, 1.0), vec2((sr.width() - 2.0 * theme::R_MD as f32).max(0.0), 1.0));
            ui.painter().rect_filled(shi, 0.5, Color32::from_white_alpha(24));
        }

        ui.add_space(6.0);

        // Full Library grid + elevated right-side Game Details card matching the other tabs.
        let mut content = ui.available_rect_before_wrap();
        if let Some(key) = self.lib.selected.clone() {
            let (det_ease, det_slide) = self.details_anim(&ctx);
            let wide = ui.available_width() >= 1120.0;
            egui::Panel::right("embedded-game-details")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(if wide { 424.0 } else { 392.0 })
                .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(Margin { left: (8 + det_slide).max(0), right: (20 - det_slide).max(0), top: 6, bottom: 14 }))
                .show(ui, |ui| {
                    if det_ease < 1.0 {
                        ui.multiply_opacity(det_ease);
                    }
                    let card_out = egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(theme::SURFACE.r(), theme::SURFACE.g(), theme::SURFACE.b(), 248))
                        .stroke(egui::Stroke::new(1.0, theme::line_strong()))
                        .corner_radius(egui::CornerRadius::same(14))
                        .shadow(egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(76) })
                        .inner_margin(Margin::ZERO)
                        .show(ui, |ui| self.details(ui, key));
                    let pr = card_out.response.rect;
                    let phi = Rect::from_min_size(pr.min + vec2(14.0, 1.0), vec2((pr.width() - 28.0).max(0.0), 1.0));
                    ui.painter().rect_filled(phi, 0.5, Color32::from_white_alpha(26));
                });
        } else {
            self.details_anim_at = None;
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(Margin { left: 0, right: 16, top: 0, bottom: 0 }))
            .show(ui, |ui| {
                content = ui.max_rect();
                let p = ui.painter();
                let full = ui.clip_rect();
                fx::light(p, pos2(full.left() + full.width() * 0.3, full.top() - 40.0), vec2(full.width() * 0.6, 260.0), ACCENT.gamma_multiply(0.06));
                self.library(ui);
            });

        if let Some(mut stage) = self.input_stage.take() {
            let key = stage.game_key.clone();
            let mut o = self.settings.options(&key);
            let count = usize::from(o.players.clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8));
            let names: Vec<String> = (0..count).map(|i| self.player_name(i as u32)).collect();
            let pads = self.nav.pads.devices();
            let active_pad = self.nav.pads.active_device();
            let kbm = crate::host::input_hub::list_kbm_devices();
            let (closed, changed) = input_stage::show_modal(&ctx, &mut stage, &mut o, &names, &pads, active_pad.as_ref(), &kbm);
            if changed {
                self.settings.games.insert(key, o);
                self.save_settings();
            }
            if closed {
                self.nav.focus_configure = true;
                ctx.request_repaint();
            } else {
                self.input_stage = Some(stage);
            }
        }
        self.snackbar(&ctx, content);
        outcome
    }

    /// Draws the Players configuration sections (rooms, public sessions, invites/voice,
    /// internet toggle, player names) inline inside `ShellUi`'s unified `Players` panel;
    /// returns `(before, after)` `Prefs` whenever any setting changed.
    pub(crate) fn draw_together_embedded_sections(&mut self, ui: &mut egui::Ui) -> Option<(store::Prefs, store::Prefs)> {
        let before = self.settings.prefs.clone();
        self.together_embedded_sections(ui);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    /// Takes any transient snackbar message emitted by embedded `Players` cards so `ShellUi`
    /// can present it with its unified toast pill.
    pub(crate) fn take_embedded_snack(&mut self) -> Option<(String, bool)> {
        self.snack.take().map(|s| (s.text, s.ok))
    }

    /// Draws the complete Settings page inside `ShellUi`; returns `(before, after)` `Prefs`
    /// whenever any preference changed so the live session diffs only the edited fields.
    pub(crate) fn draw_settings_embedded(&mut self, ui: &mut egui::Ui) -> Option<(store::Prefs, store::Prefs)> {
        let before = self.settings.prefs.clone();
        let content = ui.available_rect_before_wrap();
        self.settings_page(ui);
        self.snackbar(ui.ctx(), content);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    /// Arms `first_focus` on the next embedded Play Together / Settings frame so gamepad
    /// navigation lands directly inside the panel rather than the top bar.
    pub(crate) fn request_embedded_focus(&mut self) {
        self.nav.focus_first = true;
    }

    #[cfg(windows)]
    pub(super) fn enable_inprocess_split(&mut self) {
        self.inprocess_split_enabled = true;
    }

    #[cfg(windows)]
    pub(super) fn set_window_chrome(&mut self, custom_chrome: bool, maximized: bool) {
        self.custom_chrome = custom_chrome;
        self.window_maximized = maximized;
    }

    #[cfg(windows)]
    pub(super) fn reset_gpu_context(&mut self, ctx: egui::Context) {
        self.ctx = ctx;
        self.icons.icons.clear();
    }

    #[cfg(windows)]
    pub(super) fn take_inprocess_split(&mut self) -> Option<(String, String, Vec<String>, u8)> {
        self.pending_inprocess_split.take()
    }

    #[cfg(windows)]
    pub(super) fn on_inprocess_split_ended(&mut self, key: &str, name: &str, split_players: u8, result: Result<u32, String>) {
        self.lib.selected = Some(key.to_string());
        self.lib.reload_recent();
        let loaded = Settings::load();
        if !loaded.unread {
            self.settings = loaded.clone();
            self.settings_base = loaded;
            self.settings_seen = store::Settings::modified();
        }
        self.lib.rebuild(&self.settings);
        if let Err(err) = result {
            self.say(t!("snack.didnt_start_split", game = name, why = err), false);
        } else if let Ok(code) = result
            && code != 0
        {
            self.say(format!("{name} ({split_players}P) exited with code {code}"), false);
        }
    }

    #[cfg(windows)]
    pub(super) fn save_window_place(&mut self, place: Option<store::WindowPlace>) {
        let Some(place) = place else { return };
        if self.settings.window != Some(place) {
            self.settings.window = Some(place);
            self.save_settings();
        }
    }

    fn rebuild(&mut self) {
        self.lib.rebuild(&self.settings);
    }

    /// `rekey_moved` once a whole scan is in (until then the game may not be).
    fn rekey_moved_games(&mut self) {
        if rekey_moved(&mut self.settings, &self.lib.entries) {
            self.save_settings();
            self.rebuild();
        }
    }

    fn rescan(&mut self) {
        self.lib.rescan(&self.ctx, &self.settings);
    }

    fn hidden(&self, key: &str) -> bool {
        self.settings.hidden.iter().any(|h| h == key)
    }

    /// The keys of the games the player added, for `in_category`: worked out once for a
    /// pass over the library, not once a game.
    fn added_keys(&self) -> HashSet<String> {
        self.settings.added.iter().map(|p| store::key_of(p)).collect()
    }

    fn in_category(&self, g: &Game, key: &str, c: Category, added: &HashSet<String>) -> bool {
        let hidden = self.hidden(key);
        match c {
            Category::Hidden => hidden,
            _ if hidden => false,
            Category::All => true,
            Category::Recent => self.lib.recent.contains_key(key),
            Category::Source(s) => g.source == s && !(s == Source::Added && !added.contains(key)),
        }
    }

    /// Where a game came from, as the player sees it.
    fn origin(&self, g: &Game, key: &str) -> &'static str {
        if g.source == Source::Added && !self.is_added(key) { t!("source.recent") } else { source_name(g.source) }
    }

    fn is_added(&self, key: &str) -> bool {
        self.settings.added.iter().any(|p| store::key_of(p) == key)
    }

    /// How many games each filter has, in one pass over the library (drawn every frame).
    fn counts(&self) -> Vec<(Category, usize)> {
        let mut counts: Vec<(Category, usize)> = [Category::All, Category::Recent]
            .into_iter()
            .chain([Source::Steam, Source::Epic, Source::Gog, Source::Xbox, Source::Folder, Source::Added].map(Category::Source))
            .chain([Category::Hidden])
            .map(|c| (c, 0))
            .collect();
        let added = self.added_keys();
        for g in &self.lib.entries {
            let key = store::key_of(&g.exe);
            for (c, n) in counts.iter_mut() {
                if self.in_category(g, &key, *c, &added) {
                    *n += 1;
                }
            }
        }
        counts
    }

    /// The filters with games in them, in order, and how many each has.
    fn categories(&self) -> Vec<(Category, usize)> {
        self.counts()
            .into_iter()
            .filter(|&(c, n)| matches!(c, Category::All | Category::Recent) || n > 0)
            .collect()
    }

    /// What the grid shows: the filter, or All narrowed by the search.
    fn visible(&self) -> Vec<usize> {
        let needle = self.lib.search.trim().to_lowercase();
        let shown = self.lib.shown();
        let added = self.added_keys();
        let mut v: Vec<usize> = self
            .lib
            .entries
            .iter()
            .enumerate()
            .filter(|(_, g)| {
                let key = store::key_of(&g.exe);
                self.in_category(g, &key, shown, &added) && (needle.is_empty() || g.name.to_lowercase().contains(&needle) || key.contains(&needle))
            })
            .map(|(i, _)| i)
            .collect();
        if shown == Category::Recent {
            v.sort_by_key(|i| std::cmp::Reverse(self.lib.recent.get(&store::key_of(&self.lib.entries[*i].exe)).copied()));
        }
        v
    }

    fn say(&mut self, msg: impl Into<String>, ok: bool) {
        self.snack = Some(Snack { text: msg.into(), ok, at: Instant::now() });
    }

    /// peerparty.exe's arguments for a game with these options.
    fn command(&self, g: &Game, o: &GameOptions) -> Vec<String> {
        let mut args = Vec::new();
        // Never --copy-saves: that is for one start only (`plan`), not for a command line
        // kept in a .bat or copied from the game's page.
        if o.uses_split_screen() && g.source != Source::Xbox {
            args.push("--split-screen".into());
            args.push("--instances".into());
            args.push(o.players.clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8).to_string());
            args.push("--layout".into());
            args.push(o.split_layout_arg());
            if let Some(inputs) = o.split_inputs_arg() {
                args.push("--inputs".into());
                args.push(inputs);
            }
            if o.split_no_kbm && !o.has_kbm_player() {
                args.push("--no-kbm".into());
            }
            if !o.split_stagger.is_empty() && !o.split_stagger.eq_ignore_ascii_case("smart") {
                args.push("--stagger".into());
                args.push(o.split_stagger.clone());
            }
            if o.split_no_sync {
                args.push("--no-sync".into());
            }
            let scale = o.effective_split_render_scale();
            if scale < 100 {
                args.push("--render-scale".into());
                args.push(scale.to_string());
            }
            if o.split_no_upscale {
                args.push("--no-upscale".into());
            }
            if let Some(fps) = o.split_fps.to_arg() {
                args.push("--fps".into());
                args.push(fps);
            }
            if o.split_no_vram_budget {
                args.push("--no-vram-budget".into());
            }
            if o.split_no_cpu_balance {
                args.push("--no-cpu-balance".into());
            }
            if o.split_monitor >= 2 {
                args.push("--monitor".into());
                args.push(o.split_monitor.to_string());
            }
        } else if o.players >= 2 && g.source != Source::Xbox {
            args.push("--multi-instance".into());
        } else if o.play_as >= 2 && g.source != Source::Xbox {
            // Alone, as another player: that player's saves and name.
            args.push("--player".into());
            args.push(o.play_as.min(peerparty_protocol::saves::MAX_PLAYERS as u8).to_string());
        }
        // The game page's network switch, said on the command line too, so a .bat or a
        // copied command keeps it even where ui.json says otherwise.
        if o.official_servers {
            args.push("--set".into());
            args.push("network=official".into());
        }
        args.push(o.exe.clone().unwrap_or_else(|| g.exe.clone()).to_string_lossy().into_owned());
        args.extend(store::split_args(&o.args));
        args
    }

    fn play(&mut self, key: &str) {
        let Some(g) = self.lib.game(key).cloned() else { return };
        let mut o = self.settings.options(key);
        // An Xbox app game runs one copy per PC.
        if g.source == Source::Xbox {
            o.players = 1;
            o.split_screen = false;
        }
        // No bursts of copies, whatever asks (a stuck key, a held button, a script):
        // another instance only once the last one has had a few seconds to start.
        if self.sessions.sessions.iter().any(|s| s.key == key && s.started.elapsed() < START_GUARD) {
            self.say(t!("snack.still_starting", game = g.name), false);
            return;
        }
        // A copy waiting for its turn (the two-player start's second): Play starts it
        // now, rather than turning the player away or adding a third.
        if self.sessions.pending.iter().any(|p| p.key == key) {
            self.start_pending_now(key);
            return;
        }
        let running = self.sessions.running(key);
        if !running.is_empty() {
            return;
        }
        let first = 1;
        let split_players = if o.uses_split_screen() && g.source != Source::Xbox { o.players.clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8) } else { 0 };
        let plan = plan(self.command(&g, &o), o.players, o.split_screen, false, g.source == Source::Xbox);
        if self.embedded_live_session {
            self.pending_switch_game = Some(SwitchGameRequest {
                key: key.into(),
                name: g.name.clone(),
                args: plan.now,
                split_players,
            });
            return;
        }
        // Evict all decoded library cover art immediately before launching so game RAM/VRAM stays clean.
        self.ctx.forget_all_images();
        if self.inprocess_split_enabled && split_players >= 2 {
            self.sessions.spark = Some((Instant::now(), self.sessions.next_session.wrapping_mul(7919)));
            self.say(t!("snack.started_split", game = g.name, n = split_players), true);
            self.pending_inprocess_split = Some((key.into(), g.name.clone(), plan.now, split_players));
            return;
        }
        if !self.spawn(key, &g.name, plan.now, first, split_players) {
            return;
        }
        self.sessions.spark = Some((Instant::now(), self.sessions.next_session.wrapping_mul(7919)));
        match plan.later {
            Some(args) => {
                let delay = self.settings.second_delay.max(1);
                self.sessions.pending.push(PendingStart { at: Instant::now() + Duration::from_secs(delay as u64), key: key.into(), name: g.name.clone(), args, player: first + 1 });
                // The window minimizes once the second copy has started (`tick`): until
                // then its countdown, Start now and Cancel stay in view.
                self.say(t!("snack.started_two", game = g.name, n = delay), true);
            }
            None if split_players >= 2 => {
                self.say(t!("snack.started_split", game = g.name, n = split_players), true);
                self.minimize_after_start();
            }
            None => {
                self.say(t!("snack.started", game = g.name), true);
                self.minimize_after_start();
            }
        }
    }

    /// Starts a game's waiting copy now (Play, or Start now on the Now playing card).
    fn start_pending_now(&mut self, key: &str) {
        let Some(i) = self.sessions.pending.iter().position(|p| p.key == key) else { return };
        let p = self.sessions.pending.remove(i);
        if self.spawn(&p.key, &p.name, p.args, p.player, 0) {
            self.sessions.spark = Some((Instant::now(), self.sessions.next_session.wrapping_mul(7919)));
            self.say(t!("snack.started", game = p.name), true);
            self.minimize_after_start();
        }
    }

    /// Close all on the Now playing card.
    fn close_all(&mut self) {
        let asked = self.sessions.close_all();
        self.say(t!("snack.closing_all", n = asked), asked > 0);
    }

    /// Cancel on the Now playing card: the waiting copy won't start.
    fn cancel_pending(&mut self, key: &str) {
        if let Some(i) = self.sessions.pending.iter().position(|p| p.key == key) {
            let p = self.sessions.pending.remove(i);
            self.say(t!("snack.copy_cancelled", game = p.name, player = p.player), true);
        }
    }

    /// "After launch: minimize": out of the game's way, once the spark has shown.
    fn minimize_after_start(&self) {
        if self.settings.after_launch == "minimize" {
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            });
        }
    }

    /// Starts peerparty.exe for a game; a thread of its own waits for it to end.
    fn spawn(&mut self, key: &str, name: &str, args: Vec<String>, player: u8, split_players: u8) -> bool {
        match self.sessions.spawn(&self.ctx, key, name, args, player, split_players) {
            Ok(()) => true,
            Err(e) => {
                self.say(t!("snack.cant_start", error = e), false);
                false
            }
        }
    }

    /// Picks up settings a running game's overlay changed (they live in the same file).
    fn reload_prefs(&mut self) {
        // Looked at twice a second, not every frame (a file's time is a system call).
        thread_local!(static CHECKED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) });
        if CHECKED.get().is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(500)) {
            return;
        }
        CHECKED.set(Some(std::time::Instant::now()));
        let m = store::Settings::modified();
        if m.is_some() && m != self.settings_seen {
            let loaded = Settings::load();
            if loaded.unread {
                return;
            }
            self.settings_seen = m;
            // All of it, not just the preferences: a split-screen session's Layout
            // Studio saves a game's layout and VSync, and the next start from this
            // window built its command line from the options as they were before.
            let merged = self.settings.merged_with(&self.settings_base, &loaded);
            let games_changed = merged.games != self.settings.games;
            self.settings = merged;
            self.settings_base = loaded;
            if games_changed {
                eprintln!("peerparty: settings: game options changed in ui.json by another PeerParty (a session's Layout Studio, say): taken in");
            }
        }
    }

    fn save_settings(&mut self) {
        let saved = self.settings.save_over(&self.settings_base);
        self.settings = saved.clone();
        self.settings_base = saved;
        self.settings_seen = store::Settings::modified();
    }

    /// Starts due second copies, notices games that ended, and keeps the process out of
    /// a game's way while the window is behind it.
    fn tick(&mut self) {
        let now = Instant::now();
        self.reload_prefs();
        if let Some(rx) = &self.checks.fixing {
            match rx.try_recv() {
                Ok((msg, ok)) => {
                    self.checks.fixing = None;
                    self.checks.firewall.forget();
                    self.say(msg, ok);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.ctx.request_repaint_after(Duration::from_millis(300)),
                Err(_) => self.checks.fixing = None,
            }
        }
        if let Some(rx) = &self.checks.inviting {
            match rx.try_recv() {
                Ok(taken) => {
                    self.checks.inviting = None;
                    self.say(if taken { t!("snack.invite_sent") } else { t!("snack.invite_none") }, taken);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.ctx.request_repaint_after(Duration::from_millis(100)),
                Err(_) => self.checks.inviting = None,
            }
        }
        // Copies that ended first: a first copy that failed at once takes its waiting
        // second copy with it, even when that one is due in this same frame.
        while let Ok((id, code)) = self.sessions.ended_rx.try_recv() {
            let Some(i) = self.sessions.sessions.iter().position(|s| s.id == id) else { continue };
            let s = self.sessions.sessions.remove(i);
            // The game's last copy closed before the next one's turn: that one isn't
            // started on its own after everything has closed.
            if !self.sessions.sessions.iter().any(|o| o.key == s.key) {
                self.sessions.pending.retain(|p| p.key != s.key);
            }
            // PeerParty returns the game's own exit code; only a quick failure is news.
            if code != Some(0) && s.started.elapsed() < Duration::from_secs(20) {
                let text = s.stderr.lock().unwrap().clone();
                let why = why_text(&text).unwrap_or_else(|| t!("snack.exited_at_once").to_string());
                // A split-screen session is one start, not player 1's alone.
                let text = if s.split_players >= 2 { t!("snack.didnt_start_split", game = s.name, why = why) } else { t!("snack.didnt_start", game = s.name, n = s.player, why = why) };
                self.say(text, false);
            }
            self.lib.reload_recent();
            self.lib.rebuild(&self.settings);
        }
        let (due, wait): (Vec<PendingStart>, Vec<PendingStart>) = std::mem::take(&mut self.sessions.pending).into_iter().partition(|p| p.at <= now);
        self.sessions.pending = wait;
        let mut started = false;
        for p in due {
            started |= self.spawn(&p.key, &p.name, p.args, p.player, 0);
        }
        if started {
            // Two players on this PC: the window kept the countdown in view until now.
            self.minimize_after_start();
        }
        if let Some(next) = self.sessions.pending.iter().map(|p| p.at).min() {
            // The countdown shows seconds.
            self.ctx.request_repaint_after(next.saturating_duration_since(now).min(Duration::from_secs(1)));
        }
        if let Some(lasts) = self.snack.as_ref().and_then(|s| s.lasts().map(|l| (l, s.at))) {
            let left = lasts.0.saturating_sub(lasts.1.elapsed());
            if left.is_zero() {
                self.snack = None;
            } else {
                self.ctx.request_repaint_after(left);
            }
        }
        let front = self.ctx.input(|i| i.focused);
        let back = !front && !self.sessions.sessions.is_empty();
        if back != self.sessions.background {
            self.sessions.background = back;
            platform::background(back);
        }
    }

    fn apply(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Select(k) => self.select_game(Some(k)),
                Action::Play(k) => {
                    self.select_game(Some(k.clone()));
                    self.play(&k);
                }
                Action::Hide(k, hide) => {
                    self.settings.hidden.retain(|h| *h != k);
                    if hide {
                        if let Some(name) = self.lib.game(&k).map(|g| g.name.clone()) {
                            self.say(t!("snack.hidden", game = name, list = t!("filter.hidden")), true);
                        }
                        if self.lib.category != Category::Hidden && self.lib.selected.as_deref() == Some(k.as_str()) {
                            self.select_game(None);
                        }
                        self.settings.hidden.push(k);
                    }
                    self.save_settings();
                }
                Action::Reveal(p) => platform::reveal(&p),
                Action::MakeBat(k) => self.make_bat(&k),
                Action::FixFirewall(exe, public) => self.fix_firewall(exe, public),
                Action::Saves(k, op) => self.saves_op(&k, op),
            }
        }
    }

    /// Asks Windows (as administrator) to let `exe` through the firewall, off this
    /// thread; if that's declined or fails, opens the firewall's settings instead.
    fn fix_firewall(&mut self, exe: PathBuf, public: bool) {
        if self.checks.fixing.is_some() {
            return;
        }
        let ctx = self.ctx.clone();
        self.checks.fixing = Some(shared::spawn_firewall_fix(self.sessions.peerparty.clone(), exe, public, move || ctx.request_repaint()));
        self.say(t!("snack.firewall_asking"), true);
    }

    /// The firewall's verdict for a game played through PeerParty (none for an Xbox app
    /// game, whose rules are its package's), with its program.
    fn firewall_for(&mut self, key: &str) -> Option<(firewall::Verdict, PathBuf)> {
        let g = self.lib.game(key)?;
        if g.source == Source::Xbox {
            return None;
        }
        let exe = self.settings.options(key).exe.unwrap_or_else(|| g.exe.clone());
        let ctx = self.ctx.clone();
        let v = self.checks.firewall.verdict_nonblocking(&exe, move || ctx.request_repaint())?;
        Some((v, exe))
    }

    fn make_bat(&mut self, key: &str) {
        let Some(g) = self.lib.game(key).cloned() else { return };
        let o = self.settings.options(key);
        let safe: String = g.name.chars().filter(|c| !r#"\/:*?"<>|"#.contains(*c)).collect();
        let split = o.uses_split_screen() && g.source != Source::Xbox;
        let file = if split {
            format!("{safe} ({}p split screen).bat", o.players.clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8))
        } else if o.players >= 2 && g.source != Source::Xbox {
            format!("{safe} (2 players).bat")
        } else {
            format!("{safe}.bat")
        };
        let dir = self.sessions.peerparty.parent().map(Path::to_path_buf).unwrap_or_default();
        if self.embedded_live_session {
            self.say(t!("shell.file_dialogs_desktop"), false);
            return;
        }
        let Some(path) = rfd::FileDialog::new().set_title(t!("dialog.save_bat")).set_directory(&dir).set_file_name(&file).add_filter("Batch file", &["bat"]).save_file() else {
            return;
        };
        let pp = if path.parent() == Some(dir.as_path()) { "%~dp0peerparty.exe".to_string() } else { bat_text(&self.sessions.peerparty.display().to_string()) };
        let args = self.command(&g, &o);
        let second_after = (!split && o.players >= 2 && g.source != Source::Xbox).then_some(self.settings.second_delay);
        let text = bat_file(&g.name, &pp, &args, second_after);
        match std::fs::write(&path, text) {
            Ok(()) => self.say(t!("snack.saved", path = path.display()), true),
            Err(e) => self.say(t!("snack.cant_save", path = path.display(), error = e), false),
        }
    }

    fn add_game(&mut self) {
        if self.embedded_live_session {
            self.say(t!("shell.file_dialogs_desktop"), false);
            return;
        }
        let Some(exe) = rfd::FileDialog::new().set_title(t!("dialog.add_game")).add_filter("Programs", &["exe"]).pick_file() else {
            return;
        };
        let key = store::key_of(&exe);
        if !self.settings.added.iter().any(|p| store::key_of(p) == key) {
            self.settings.added.push(exe.clone());
            self.save_settings();
        }
        self.rebuild();
        self.view = View::Library;
        self.select_game(Some(key));
        self.lib.search.clear();
        let added = self.added_keys();
        if !self.lib.entries.iter().any(|g| self.in_category(g, &store::key_of(&g.exe), self.lib.category, &added)) {
            self.lib.category = Category::All;
        }
    }

    fn add_folder(&mut self) {
        if self.embedded_live_session {
            self.say(t!("shell.file_dialogs_desktop"), false);
            return;
        }
        let Some(dir) = rfd::FileDialog::new().set_title(t!("dialog.add_folder")).pick_folder() else {
            return;
        };
        if !self.settings.folders.contains(&dir) {
            self.settings.folders.push(dir);
            self.save_settings();
            self.rescan();
        }
    }

    /// Asks the game that was last in front (this window is, now) to invite everyone
    /// on the network, off this thread; `tick` says whether a game took it up.
    fn invite_everyone(&mut self) {
        if self.checks.inviting.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::signal_invite(true).unwrap_or(false));
            ctx.request_repaint();
        });
        self.checks.inviting = Some(rx);
    }

    fn request_icons(&mut self, keys: Vec<String>) {
        for key in keys {
            if self.icons.icons.contains_key(&key) {
                continue;
            }
            let Some(g) = self.lib.game(&key) else { continue };
            let exe = self.settings.options(&key).exe.unwrap_or_else(|| g.exe.clone());
            let png = g.art.clone().filter(|a| a.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")));
            let picture = g.cover.clone().or_else(|| g.art.clone());
            self.icons.icons.insert(key.clone(), IconSlot::Loading);
            let _ = self.icons.tx.send(IconJob { key, exe, png, picture });
        }
    }

    // ---- controller and keyboard ----

    /// Turns controller presses into what they do here. The game grid takes them itself
    /// (`pad_fire`); anywhere else the d-pad becomes the arrow keys and A becomes Enter,
    /// so they move egui's focus and press what it's on. B goes back, Y to the next
    /// place, the shoulders through the library's filters or Settings' sections.
    fn controller(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let front = raw.focused && platform::in_front();
        self.nav.pads.set_front(front);
        let now = Instant::now();
        let held = if front { self.nav.pads.held() } else { 0 };
        if self.nav.recording.is_some() {
            if front {
                self.record_chord(held, now);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        if self.nav.binding_input.is_some() || self.input_stage.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
            return;
        }
        let (b, pressed) = self.nav.pad_gate.filter(front, held, now);
        if !front {
            self.nav.repeat.reset();
            return;
        }
        let dirs = b & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
        let fire = pressed | self.nav.repeat.step(dirs, now);
        if fire == 0 {
            return;
        }
        self.nav.pad_mode = true;
        widgets::set_nav_mode(true);
        let focused = ctx.memory(|m| m.focused());
        let popup = egui::Popup::is_any_open(ctx);
        let key = |raw: &mut egui::RawInput, k: Key| {
            for pressed in [true, false] {
                raw.events.push(egui::Event::Key { key: k, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
            }
        };
        // B dismisses a problem's snack first.
        if fire & pad::EAST != 0 && !popup && self.welcome.is_none() && self.snack.as_ref().is_some_and(|s| !s.ok) {
            self.snack = None;
            return;
        }
        if self.welcome.is_some() {
            if self.welcome.as_ref().is_some_and(|w| w.is_closing()) {
                return;
            }
            if fire & pad::EAST != 0 {
                if let Some(w) = self.welcome.as_mut() {
                    if w.step == 0 && w.again_mode() {
                        w.begin_close(false);
                        ctx.request_repaint();
                        return;
                    }
                    w.back();
                }
            }
            if focused.is_none() && fire & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT | pad::SOUTH) != 0 {
                self.nav.focus_first = true;
                return;
            }
            self.keys_for(raw, fire, &key);
            return;
        }
        if fire & pad::NORTH != 0 && !popup {
            let i = View::ALL.iter().position(|v| *v == self.view).unwrap_or(0);
            self.open_view(View::ALL[(i + 1) % View::ALL.len()], true);
            return;
        }
        if fire & (pad::LB | pad::RB) != 0 && !popup {
            let d = if fire & pad::RB != 0 { 1 } else { -1 };
            match self.view {
                View::Library => {
                    let cats = self.categories();
                    let i = cats.iter().position(|(c, _)| *c == self.lib.shown()).unwrap_or(0) as i32;
                    self.lib.pick_category(cats[(i + d).rem_euclid(cats.len() as i32) as usize].0);
                }
                View::Settings => {
                    self.set_settings_tab(self.settings_tab.step(d), true);
                }
                View::Together => {}
            }
        }
        if fire & pad::EAST != 0 {
            if popup {
                key(raw, Key::Escape);
            } else if let Some(id) = focused {
                ctx.memory_mut(|m| m.surrender_focus(id));
                if self.view != View::Library {
                    self.open_view(View::Library, false);
                }
            } else if self.view != View::Library {
                self.open_view(View::Library, false);
            } else if !self.lib.search.is_empty() {
                self.lib.search.clear();
            } else {
                self.lib.selected = None;
            }
            return;
        }
        let in_grid = self.view == View::Library && focused.is_none();
        if in_grid {
            if fire & pad::WEST != 0 && self.lib.selected.is_some() {
                self.nav.focus_play = true;
                return;
            }
            self.nav.pad_fire |= fire;
            return;
        }
        // Down from the library's top bar goes back to the grid.
        if self.view == View::Library && fire & pad::DOWN != 0 && focused.is_some_and(|f| self.lib.top_bar_ids.contains(&f)) {
            if let Some(id) = focused {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
            return;
        }
        self.keys_for(raw, fire, &key);
    }

    /// Recording the chord: two or more buttons (Home aside) held unchanged for a second
    /// become it, as in the overlay; nothing held for a while gives up.
    fn record_chord(&mut self, pad: u32, now: Instant) {
        let Some((started, held, since)) = self.nav.recording else { return };
        let buttons = pad & !pad::HOME;
        if buttons != held {
            self.nav.recording = Some((started, buttons, now));
        } else if buttons.count_ones() >= 2 && now - since >= crate::host::CHORD_HOLD {
            self.settings.prefs.hotkeys.chord = buttons;
            self.save_settings();
            self.nav.recording = None;
            // The buttons still held don't press anything here once it's done.
            self.nav.pad_gate = padgate::PadGate::default();
            eprintln!("peerparty: overlay chord recorded: {}", pad::names(buttons));
            self.say(t!("toast.chord_set", buttons = pad::names(buttons)), true);
        } else if buttons.count_ones() < 2 && now - started >= crate::host::RECORD_FOR {
            self.nav.recording = None;
            self.say(t!("toast.chord_none"), false);
        }
    }

    fn keys_for(&self, raw: &mut egui::RawInput, fire: u32, key: &dyn Fn(&mut egui::RawInput, Key)) {
        for (bit, k) in [(pad::UP, Key::ArrowUp), (pad::DOWN, Key::ArrowDown), (pad::LEFT, Key::ArrowLeft), (pad::RIGHT, Key::ArrowRight), (pad::SOUTH, Key::Enter)] {
            if fire & bit != 0 {
                key(raw, k);
            }
        }
    }

    /// The grid's own controller handling: the d-pad moves through the games, A plays.
    fn grid_pad(&mut self, ctx: &egui::Context) {
        let fire = std::mem::take(&mut self.nav.pad_fire);
        if fire == 0 {
            return;
        }
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        let keys: Vec<String> = visible.iter().map(|&i| store::key_of(&self.lib.entries[i].exe)).collect();
        let at = self.lib.selected.as_ref().and_then(|k| keys.iter().position(|x| x == k));
        let step = if self.settings.list_view { 1 } else { self.lib.grid_cols.max(1) as i32 };
        if fire & pad::UP != 0 && at.is_some_and(|a| (a as i32) < step) {
            self.nav.focus_first = true;
            ctx.request_repaint();
            return;
        }
        let mv = |d: i32| at.map_or(0, |a| (a as i32 + d).clamp(0, keys.len() as i32 - 1) as usize);
        let next = if fire & pad::RIGHT != 0 {
            Some(mv(1))
        } else if fire & pad::LEFT != 0 {
            Some(mv(-1))
        } else if fire & pad::DOWN != 0 {
            Some(mv(step))
        } else if fire & pad::UP != 0 {
            Some(mv(-step))
        } else {
            None
        };
        if let Some(n) = next {
            self.select_game(Some(keys[n].clone()));
            self.lib.scroll_to_selected = true;
        }
        if fire & pad::SOUTH != 0 {
            match &self.lib.selected {
                Some(k) => {
                    let k = k.clone();
                    self.nav.pad_gate.played(Instant::now());
                    self.play(&k);
                }
                None => self.select_game(Some(keys[0].clone())),
            }
        }
    }

    fn select_game(&mut self, key: Option<String>) {
        if self.lib.selected != key {
            self.details_anim_at = if key.is_some() && theme::effects() { Some(Instant::now()) } else { None };
            self.lib.selected = key;
        }
    }

    fn details_anim(&mut self, ctx: &egui::Context) -> (f32, i8) {
        if !theme::effects() {
            self.details_anim_at = None;
            return (1.0, 0);
        }
        let Some(at) = self.details_anim_at else {
            return (1.0, 0);
        };
        let t = (at.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0);
        if t < 1.0 {
            ctx.request_repaint();
            let ease = 1.0 - (1.0 - t).powi(3);
            (ease, ((1.0 - ease) * 8.0).round() as i8)
        } else {
            self.details_anim_at = None;
            (1.0, 0)
        }
    }

    pub(super) fn set_settings_tab(&mut self, next: settings::Tab, focus: bool) {
        if self.settings_tab != next {
            let old_idx = settings::Tab::ALL.iter().position(|t| *t == self.settings_tab).unwrap_or(0);
            let new_idx = settings::Tab::ALL.iter().position(|t| *t == next).unwrap_or(0);
            self.settings_tab_slide_dir = if new_idx >= old_idx { 1.0 } else { -1.0 };
            self.settings_tab_anim_at = Some(Instant::now());
            self.settings_tab = next;
        }
        if focus {
            self.nav.focus_first = true;
        }
    }

    fn open_view(&mut self, v: View, focus: bool) {
        if self.view != v {
            let old_idx = View::ALL.iter().position(|x| *x == self.view).unwrap_or(0);
            let new_idx = View::ALL.iter().position(|x| *x == v).unwrap_or(0);
            self.view_slide_dir = if new_idx >= old_idx { 1.0 } else { -1.0 };
            self.view_anim_at = Some(Instant::now());
            self.nav.focus_configure = false;
            if self.view == View::Together {
                self.together.clear_confirmations();
            }
            self.ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        if self.view == View::Library && v != View::Library {
            // Free decoded library cover art whenever the Library tab isn't in view.
            self.ctx.forget_all_images();
        }
        self.view = v;
        self.nav.focus_first = focus && v != View::Library;
        if v == View::Together {
            self.together.refresh();
        }
    }

    // ---- drawing ----

    /// Unified top navigation bar shared across Desktop and Couch / Steam Deck modes
    /// (matching the in-session zoom-out top tab bar via `shell_chrome` so out-of-game and
    /// in-game are literally one continuous shell).
    fn unified_top_bar(&mut self, ui: &mut egui::Ui) {
        let full = ui.max_rect();
        #[cfg(windows)]
        {
            self.titlebar_drag_rect = None;
        }
        shell_chrome::top_bar_backdrop(ui, full, 255);
        let mut start_now: Option<String> = None;
        let mut cancel_pending: Option<String> = None;
        let mut invite = false;
        let mut close_all = false;
        egui::Frame::new().inner_margin(Margin::symmetric(16, 0)).show(ui, |ui| {
        ui.set_min_height(shell_chrome::TOP_BAR_H);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            shell_chrome::brand_header(ui, "PeerParty", false);
            ui.add_space(10.0);
            let mut tab_strip = shell_chrome::TabStrip::begin(ui, "shell-top-tabs");
            for v in View::ALL {
                let active = self.view == v;
                let badge = match v {
                    View::Library if !self.lib.entries.is_empty() => Some(self.lib.entries.len().to_string()),
                    _ => None,
                };
                if shell_chrome::tab_pill_in_strip(ui, &mut tab_strip, Some(v.icon()), v.name(), badge.as_deref(), false, active).clicked() {
                    self.open_view(v, false);
                }
            }
            tab_strip.finish(ui);
            if self.sessions.sessions.is_empty() {
                self.sessions.confirm_close = false;
                self.sessions.confirm_close_focus = false;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if self.custom_chrome && !self.embedded_live_session {
                    if let Some(act) = shell_chrome::window_controls(ui, self.window_maximized) {
                        match act {
                            shell_chrome::WindowChromeAction::Minimize => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                            shell_chrome::WindowChromeAction::ToggleMaximize => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!self.window_maximized)),
                            shell_chrome::WindowChromeAction::Close => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                        }
                    }
                    ui.add_space(6.0);
                }
                ui.spacing_mut().item_spacing.x = 6.0;
                if !self.sessions.sessions.is_empty() || !self.sessions.pending.is_empty() {
                    if !self.sessions.sessions.is_empty() {
                        if !self.sessions.confirm_close {
                            if widgets::button(ui, Some(Icon::Close), t!("nav.close_all"), widgets::Kind::Secondary).clicked() {
                                self.sessions.confirm_close = true;
                                self.sessions.confirm_close_focus = widgets::nav_mode();
                            }
                        } else {
                            if widgets::button(ui, Some(Icon::Close), t!("nav.close_all_confirm"), widgets::Kind::Danger).clicked() {
                                close_all = true;
                                self.sessions.confirm_close = false;
                                self.sessions.confirm_close_focus = false;
                            }
                            let cancel = widgets::button(ui, None, t!("common.cancel"), widgets::Kind::Ghost);
                            if std::mem::take(&mut self.sessions.confirm_close_focus) {
                                cancel.request_focus();
                            }
                            if cancel.clicked() {
                                self.sessions.confirm_close = false;
                            }
                        }
                        if widgets::button(ui, Some(Icon::People), t!("nav.invite_everyone"), widgets::Kind::Secondary)
                            .on_hover_text(t!("nav.invite_everyone_tip"))
                            .clicked()
                        {
                            invite = true;
                        }
                    }
                    if let Some(pend) = self.sessions.pending.first() {
                        let left = pend.at.saturating_duration_since(Instant::now()).as_secs() + 1;
                        if widgets::icon_button(ui, Icon::Close, t!("common.cancel")).clicked() {
                            cancel_pending = Some(pend.key.clone());
                        }
                        if widgets::button(ui, None, t!("nav.start_now"), widgets::Kind::Primary).clicked() {
                            start_now = Some(pend.key.clone());
                        }
                        ui.label(egui::RichText::new(t!("nav.instance_in", game = pend.name, player = pend.player, n = left)).size(12.0).color(TEXT2));
                    } else {
                        let count = self.sessions.sessions.len();
                        shell_chrome::status_pill(ui, &t!("shell.n_running", n = count), Some(theme::GOOD), false);
                    }
                } else {
                    shell_chrome::status_pill(ui, &format!("v{}", env!("CARGO_PKG_VERSION")), None, false);
                    let summary = together::summary(&self.settings.prefs);
                    if !summary.is_empty() {
                        let dot = if !self.settings.prefs.room.is_empty() || self.settings.prefs.public {
                            Some(if self.settings.prefs.internet { theme::GOOD } else { theme::WARN })
                        } else {
                            Some(ACCENT)
                        };
                        if shell_chrome::status_pill(ui, &summary, dot, true).clicked() {
                            self.open_view(View::Together, false);
                        }
                    }
                }
                if self.custom_chrome && !self.embedded_live_session {
                    let mut drag_rect = ui.available_rect_before_wrap();
                    drag_rect.min.y = full.min.y;
                    drag_rect.max.y = full.max.y;
                    if drag_rect.width() > 4.0 {
                        #[cfg(windows)]
                        {
                            self.titlebar_drag_rect = Some(drag_rect);
                        }
                        #[cfg(not(windows))]
                        {
                            let bar_resp = ui.interact(drag_rect, ui.scope_id().with("titlebar-drag"), Sense::click_and_drag());
                            if bar_resp.double_clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!self.window_maximized));
                            } else if bar_resp.drag_started_by(egui::PointerButton::Primary) {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                            }
                        }
                    }
                }
            });
        });
        });
        if invite {
            self.invite_everyone();
        }
        if close_all {
            self.close_all();
        }
        if let Some(k) = start_now {
            self.start_pending_now(&k);
        }
        if let Some(k) = cancel_pending {
            self.cancel_pending(&k);
        }
    }

    /// Unified 34px bottom hint bar shared with `draw_launching_shell` and `ShellUi`:
    /// controller glyphs while a controller is active, keyboard shortcuts on desktop,
    /// and the library game count or version on the right.
    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        let style = self.nav.pads.style;
        let right = if self.view == View::Library {
            if self.lib.scanning {
                t!("library.scanning").to_string()
            } else {
                t!("library.count", n = self.visible().len())
            }
        } else {
            format!("PeerParty v{}", env!("CARGO_PKG_VERSION"))
        };
        if self.nav.pad_mode {
            let grid = self.view == View::Library && ui.ctx().memory(|m| m.focused()).is_none() && self.welcome.is_none();
            let next = View::ALL[(View::ALL.iter().position(|v| *v == self.view).unwrap_or(0) + 1) % 3].name();
            let mut hints: Vec<(Option<Glyph>, &str, &str)> = Vec::new();
            if grid {
                hints.push((Some(Glyph::South), "", t!("hint.play")));
                if self.lib.selected.is_some() {
                    hints.push((Some(Glyph::West), "", t!("hint.options")));
                }
                hints.push((Some(Glyph::Lb), "", t!("hint.filter")));
            } else {
                hints.push((Some(Glyph::South), "", t!("hint.select")));
                if self.view == View::Settings {
                    hints.push((Some(Glyph::Lb), "", t!("hint.section")));
                }
            }
            hints.push((Some(Glyph::East), "", t!("hint.back")));
            if self.welcome.is_none() {
                hints.push((Some(Glyph::North), "", next));
            }
            shell_chrome::bottom_hint_bar(ui, &hints, style, &right);
        } else {
            let mut hints: Vec<(Option<Glyph>, &str, &str)> = Vec::new();
            match self.view {
                View::Library => {
                    hints.push((None, "Ctrl+F", t!("shell.hint_search")));
                    hints.push((None, "Ctrl+Tab", t!("shell.hint_switch_tab")));
                    if self.lib.selected.is_some() {
                        if ui.ctx().memory(|m| m.focused()).is_none() {
                            hints.push((None, "Enter", t!("hint.play")));
                        }
                        hints.push((None, "Esc", t!("shell.win_close")));
                    }
                }
                View::Together | View::Settings => {
                    hints.push((None, "Ctrl+Tab", t!("shell.hint_switch_tab")));
                    hints.push((None, "Esc", t!("hint.back")));
                }
            }
            shell_chrome::bottom_hint_bar(ui, &hints, style, &right);
        }
    }

    /// The message of the moment, floating over the bottom of the content.
    fn snackbar(&mut self, ctx: &egui::Context, area: Rect) {
        let Some(s) = &self.snack else { return };
        let age = s.at.elapsed().as_secs_f32();
        let left = s.lasts().map_or(f32::MAX, |l| l.as_secs_f32() - age);
        let fade = (age / 0.18).min(1.0).min(left / 0.3).clamp(0.0, 1.0);
        if fade < 1.0 && theme::effects() {
            ctx.request_repaint();
        }
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("snack"));
        let p = ctx.layer_painter(layer);
        let text_col = TEXT.gamma_multiply(fade);
        let g = p.layout(s.text.clone(), theme::font(13.5), text_col, (area.width() - 120.0).max(200.0));
        // A problem's snack has a close mark: it stays until it's clicked (or B).
        let w = g.size().x + if s.ok { 54.0 } else { 80.0 };
        let rect = Rect::from_center_size(pos2(area.center().x, area.bottom() - 34.0 + (1.0 - fade) * 10.0), vec2(w, g.size().y + 22.0));
        let color = if s.ok { theme::GOOD } else { theme::BAD };
        fx::shadow(&p, rect, 12.0, 24, 8, (120.0 * fade) as u8);
        fx::glow(&p, rect, 12.0, color.gamma_multiply(0.18 * fade), 14.0);
        p.rect_filled(rect, 12.0, theme::CARD_HI.gamma_multiply(fade));
        let top_hi = Rect::from_min_size(rect.min + vec2(12.0, 1.0), vec2((rect.width() - 24.0).max(0.0), 1.0));
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((26.0 * fade) as u8));
        p.rect_stroke(rect, 12.0, egui::Stroke::new(1.0, color.gamma_multiply(0.45 * fade)), egui::StrokeKind::Inside);
        let icon = if s.ok { Icon::Check } else { Icon::Warning };
        icon.paint(&p, pos2(rect.left() + 20.0, rect.center().y), 15.0, color.gamma_multiply(fade));
        p.galley(pos2(rect.left() + 38.0, rect.center().y - g.size().y / 2.0), g, text_col);
        if s.ok {
            return;
        }
        let hit = egui::Area::new(egui::Id::unique("snack-close"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .show(ctx, |ui| {
                let r = ui.allocate_rect(rect, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                widgets::ring(ui, &r, 12.0);
                r
            })
            .inner;
        let xhot = theme::anim(ctx, hit.id.with("hot"), hit.hovered() || widgets::is_focused(&hit));
        let xpress = theme::anim(ctx, hit.id.with("down"), hit.is_pointer_button_down_on());
        let xc = pos2(rect.right() - 20.0, rect.center().y);
        if xhot > 0.01 {
            p.circle_filled(xc, 11.0, Color32::from_white_alpha((22.0 * xhot * fade) as u8));
        }
        let x = theme::mix(TEXT2, TEXT, xhot);
        Icon::Close.paint(&p, xc + vec2(0.0, 0.6 * xpress), 12.0, x.gamma_multiply(fade));
        #[cfg(test)]
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("snack-rect"), rect));
        if hit.clicked() {
            self.snack = None;
        }
    }
}

/// Text inside a .bat file's line: cmd reads `%` as the start of a variable, even inside
/// quotes, so one that's meant is written twice.
fn bat_text(s: &str) -> String {
    s.replace('%', "%%")
}

/// One argument on a .bat file's command line, read twice: by cmd, which acts on
/// `& | < > ^ ( )` outside quotes (a folder named `Rock & Stone` would end the command
/// at its `&` and run the rest as another), then by peerparty.exe, which splits the
/// line by the C runtime's rules (`main::quote`): there `\"` is a quote inside the
/// argument, so backslashes before a quote are doubled (`-dir=C:\My Saves\` would
/// otherwise run into the next argument). Quoted when it's empty or holds a space or
/// a character cmd acts on.
///
/// An argument with a `"` in it can't simply be quoted: each `"` turns cmd's own
/// quoting on or off, so `a"&x&"b` would run `x`. Then every character cmd acts on,
/// the quotes included, gets cmd's escape `^`: cmd never sees a quote, acts on
/// nothing and drops the carets. A line break can't be in a .bat line at all; control
/// characters other than a tab are left out.
fn bat_arg(a: &str) -> String {
    let a: String = bat_text(a).chars().filter(|c| *c == '\t' || !c.is_control()).collect();
    if a.contains('"') {
        let mut out = String::new();
        for c in crate::crt_quote(&a).chars() {
            if "\"&|<>^()".contains(c) {
                out.push('^');
            }
            out.push(c);
        }
        out
    } else if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "&|<>^()!,;=".contains(c)) {
        crate::crt_quote(&a)
    } else {
        a
    }
}

/// What Play starts, from the game's command (`App::command`).
#[derive(Debug, PartialEq)]
struct Plan {
    /// The copy started now.
    now: Vec<String>,
    /// Two players on this PC: the second copy, started after the wait.
    later: Option<Vec<String>>,
}

/// Drops leading `--split-screen` and its companion split-screen flags from a command
/// line so adding one more copy alongside a running session starts a single
/// `--multi-instance` copy rather than a second split-screen session.
fn strip_split_flags(args: &[String]) -> Vec<String> {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--split-screen" | "--no-kbm" | "--no-sync" | "--no-upscale" | "--no-vram-budget" | "--no-cpu-balance" => i += 1,
            "--instances" | "--layout" | "--inputs" | "--names" | "--stagger" | "--render-scale" | "--fps" | "--monitor" => i += 2,
            _ => break,
        }
    }
    args[i.min(args.len())..].to_vec()
}

/// With a copy running, Play starts exactly one more, with --multi-instance (else the
/// game's single-instance check hands focus to the running copy and quits). With
/// nothing running and split screen on, one peerparty.exe starts every copy in a shared
/// window; with split screen off and two players on this PC, the second copy follows
/// later. (Which player each copy is, and its saves, the launch decides: launch.rs
/// `players_saves`.)
fn plan(command: Vec<String>, players: u8, split_screen: bool, running: bool, xbox: bool) -> Plan {
    let split = split_screen && players >= 2 && !xbox;
    if running {
        let now = if command.first().is_some_and(|a| a == "--split-screen") {
            let mut rest = strip_split_flags(&command);
            rest.insert(0, "--multi-instance".into());
            rest
        } else {
            let mut cmd = command;
            if !xbox && cmd.first().is_none_or(|a| a != "--multi-instance") {
                cmd.insert(0, "--multi-instance".into());
            }
            cmd
        };
        return Plan { now, later: None };
    }
    if split {
        return Plan { now: command, later: None };
    }
    let later = (players >= 2 && !xbox).then(|| command.clone());
    Plan { now: command, later }
}

/// The .bat that starts a game through peerparty (`pp`, as the file names it) with
/// `args`; with `second_after`, twice, that many seconds apart, for two players on this
/// PC (`start /b`: peerparty.exe is a windowed program, so it changes nothing for it,
/// and a console program in its place gets no window of its own). Names beyond ASCII
/// are written as UTF-8, which cmd reads once told to (it reads
/// the file in the console's own code page otherwise, and wouldn't find the game).
fn bat_file(name: &str, pp: &str, args: &[String], second_after: Option<u32>) -> String {
    let line = args.iter().map(|a| bat_arg(a)).collect::<Vec<_>>().join(" ");
    // A comment, on one line.
    let name: String = bat_text(name).chars().filter(|c| !c.is_control()).collect();
    let body = match second_after {
        Some(delay) => format!(
            "rem Two instances of {name} on this PC through peerparty, for two players.\r\nstart \"\" /b \"{pp}\" {line}\r\ntimeout /t {delay} /nobreak >nul\r\nstart \"\" /b \"{pp}\" {line}\r\n"
        ),
        None => format!("rem {name} through peerparty.\r\n\"{pp}\" {line} %*\r\nif errorlevel 1 pause\r\n"),
    };
    let utf8 = if body.is_ascii() { "" } else { "chcp 65001 >nul\r\n" };
    format!("@echo off\r\nsetlocal\r\n{utf8}{body}")
}

/// The name of a game's source.
fn source_name(s: Source) -> &'static str {
    match s {
        Source::Steam => "Steam",
        Source::Epic => "Epic",
        Source::Gog => "GOG",
        Source::Xbox => "Xbox",
        Source::Folder => t!("source.folder"),
        Source::Added => t!("source.added"),
    }
}

/// PeerParty's mark: delegates to the shared 3-node brand mark (`ui/shared.rs`).
fn brand_mark(p: &egui::Painter, r: Rect) {
    shared::brand_mark(p, r);
}

/// egui's file loader wants `file:///C:/...` on Windows.
fn file_uri(p: &Path) -> String {
    format!("file:///{}", p.display().to_string().replace('\\', "/"))
}

fn start_scan(ctx: &egui::Context, folders: Vec<PathBuf>, tx: Sender<Found>) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let (inner_tx, inner_rx) = channel();
        let forward = std::thread::spawn(move || {
            for f in inner_rx {
                let done = matches!(f, Found::Done);
                if tx.send(f).is_err() {
                    return;
                }
                ctx.request_repaint();
                if done {
                    return;
                }
            }
        });
        scan::scan(folders, inner_tx);
        let _ = forward.join();
    });
}

/// Icons and glow colours, off the UI thread: a folder's icon.png, else the program's
/// own icon; the glow from the game's picture (or that icon).
fn icon_worker(ctx: egui::Context) -> (Sender<IconJob>, Receiver<IconDone>) {
    let (req_tx, req_rx) = channel::<IconJob>();
    let (res_tx, res_rx) = channel();
    std::thread::spawn(move || {
        for job in req_rx {
            let thumb = |p: &Path, side: u32| {
                image::open(p).ok().map(|img| {
                    let img = img.thumbnail(side, side).to_rgba8();
                    platform::Rgba { width: img.width() as usize, height: img.height() as usize, pixels: img.into_raw() }
                })
            };
            let icon = job.png.as_deref().and_then(|p| thumb(p, 128)).or_else(|| platform::exe_icon(&job.exe, 128));
            let glow = job.picture.as_deref().and_then(|p| thumb(p, 24)).map(|t| t.pixels).or_else(|| icon.as_ref().map(|i| i.pixels.clone()));
            let glow = glow.and_then(|px| theme::glow_of(&px));
            if res_tx.send(IconDone { key: job.key, icon, glow }).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
    (req_tx, res_rx)
}

impl App {
    pub(super) fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // The pointer hides the focus ring; the keyboard and controller show it.
        for e in &raw.events {
            match e {
                egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. } => {
                    widgets::set_nav_mode(false);
                    self.nav.pad_mode = false;
                }
                egui::Event::Key { key: Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight, pressed: true, .. } => {
                    widgets::set_nav_mode(true);
                    self.nav.pad_mode = false;
                }
                _ => {}
            }
        }
        self.controller(ctx, raw);
    }

    pub(super) fn step_logic(&mut self, ctx: &egui::Context) {
        if self.lib.poll_scan(&self.settings) {
            self.rekey_moved_games();
        }
        self.icons.poll(ctx);
        self.updates_tick(ctx);
        self.tick();
        self.remember_window(ctx);
    }

    pub(super) fn draw_frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let modal_open = self.welcome.is_some() || self.input_stage.is_some();
        let popup_open = egui::Popup::is_any_open(&ctx);
        if !modal_open && !popup_open {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::F)) {
                self.open_view(View::Library, false);
                self.lib.focus_search = true;
            }
            let prev_tab = ctx.input_mut(|i| i.consume_key(egui::Modifiers { command: true, shift: true, ..egui::Modifiers::NONE }, Key::Tab));
            let next_tab = !prev_tab && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Tab));
            if prev_tab || next_tab {
                let idx = View::ALL.iter().position(|v| *v == self.view).unwrap_or(0);
                let next = if prev_tab {
                    View::ALL[(idx + View::ALL.len() - 1) % View::ALL.len()]
                } else {
                    View::ALL[(idx + 1) % View::ALL.len()]
                };
                widgets::set_nav_mode(true);
                self.nav.pad_mode = false;
                self.open_view(next, true);
            }
            for (k, v) in [(Key::Num1, View::Library), (Key::Num2, View::Together), (Key::Num3, View::Settings)] {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, k)) {
                    widgets::set_nav_mode(true);
                    self.nav.pad_mode = false;
                    self.open_view(v, true);
                    break;
                }
            }
            if self.view == View::Library
                && !self.lib.scanning
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::F5) || i.consume_key(egui::Modifiers::COMMAND, Key::R))
            {
                self.rescan();
            }
        }
        let typing = ctx.egui_wants_keyboard_input();
        if !modal_open && !typing && !popup_open && self.view == View::Library && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Slash)) {
            self.lib.focus_search = true;
        }
        if !modal_open && ctx.input(|i| i.key_pressed(Key::Escape)) && !popup_open {
            if let Some(focused) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(focused));
            } else if self.view != View::Library {
                self.open_view(View::Library, false);
            } else if self.lib.selected.is_some() {
                self.select_game(None);
            } else {
                self.lib.search.clear();
            }
        }
        let enter = !modal_open && !typing && self.view == View::Library && ctx.memory(|m| m.focused()).is_none() && ctx.input(|i| i.key_pressed(Key::Enter));
        if self.view == View::Library && !modal_open {
            if !typing && ctx.memory(|m| m.focused()).is_none() && !popup_open {
                for (k, bit) in [(Key::ArrowUp, pad::UP), (Key::ArrowDown, pad::DOWN), (Key::ArrowLeft, pad::LEFT), (Key::ArrowRight, pad::RIGHT)] {
                    if ctx.input(|i| i.key_pressed(k)) {
                        self.nav.pad_fire |= bit;
                    }
                }
                let home = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Home));
                let end = !home && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::End));
                if home || end {
                    let visible = self.visible();
                    if let Some(&idx) = if home { visible.first() } else { visible.last() } {
                        widgets::set_nav_mode(true);
                        self.nav.pad_mode = false;
                        self.select_game(Some(store::key_of(&self.lib.entries[idx].exe)));
                        self.lib.scroll_to_selected = true;
                    }
                }
            }
            self.grid_pad(&ctx);
        }

        egui::Panel::top("unified-nav")
            .resizable(false)
            .exact_size(52.0)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| self.unified_top_bar(ui));
        egui::Panel::bottom("hints")
            .exact_size(shell_chrome::BOTTOM_BAR_H)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.bottom_bar(ui);
            });
        let view_t = if theme::effects() {
            self.view_anim_at.map_or(1.0, |t| (t.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0))
        } else {
            1.0
        };
        let view_ease = if view_t < 1.0 {
            ctx.request_repaint();
            1.0 - (1.0 - view_t).powi(3)
        } else {
            self.view_anim_at = None;
            1.0
        };
        let view_slide = if view_ease < 1.0 {
            self.view_slide_dir * 10.0 * (1.0 - view_ease)
        } else {
            0.0
        };
        if let Some(key) = self.lib.selected.clone().filter(|_| self.view == View::Library) {
            let (det_ease, det_slide) = self.details_anim(&ctx);
            let panel_ease = view_ease * det_ease;
            let wide = ui.ctx().content_rect().width() >= 1180.0;
            egui::Panel::right("game")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(if wide { 436.0 } else { 412.0 })
                .frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin { left: (6 + det_slide).max(0), right: (18 - det_slide).max(0), top: 14, bottom: 14 }))
                .show(ui, |ui| {
                    if panel_ease < 1.0 {
                        ui.multiply_opacity(panel_ease);
                    }
                    let card_out = egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(theme::SURFACE.r(), theme::SURFACE.g(), theme::SURFACE.b(), 248))
                        .stroke(egui::Stroke::new(1.0, theme::line_strong()))
                        .corner_radius(egui::CornerRadius::same(14))
                        .shadow(egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(76) })
                        .inner_margin(Margin::ZERO)
                        .show(ui, |ui| self.details(ui, key));
                    let pr = card_out.response.rect;
                    let phi = Rect::from_min_size(pr.min + vec2(14.0, 1.0), vec2((pr.width() - 28.0).max(0.0), 1.0));
                    ui.painter().rect_filled(phi, 0.5, Color32::from_white_alpha(26));
                });
        } else {
            self.details_anim_at = None;
        }
        let mut content = Rect::NOTHING;
        let slide_px = view_slide.round() as i8;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin { left: (26 + slide_px).max(0), right: (26 - slide_px).max(0), top: 0, bottom: 0 })).show(ui, |ui| {
            let p = ui.painter();
            let full = ui.clip_rect();
            content = full;
            fx::light(p, pos2(full.left() + full.width() * 0.3, full.top() - 40.0), vec2(full.width() * 0.6, 280.0), ACCENT.gamma_multiply(0.07));
            fx::light(p, pos2(full.right() + 40.0, full.top() + full.height() * 0.35), vec2(320.0, full.height() * 0.5), theme::VIOLET.gamma_multiply(0.05));
            if view_ease < 1.0 {
                ui.multiply_opacity(view_ease);
            }
            match self.view {
                View::Library => self.library(ui),
                View::Together => self.together_page(ui),
                View::Settings => self.settings_page(ui),
            }
        });
        if self.welcome.is_some() {
            self.welcome_modal(&ctx);
        }
        if let Some(mut stage) = self.input_stage.take() {
            let key = stage.game_key.clone();
            let mut o = self.settings.options(&key);
            let count = usize::from(o.players.clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8));
            let names: Vec<String> = (0..count).map(|i| self.player_name(i as u32)).collect();
            let pads = self.nav.pads.devices();
            let active_pad = self.nav.pads.active_device();
            let kbm = crate::host::input_hub::list_kbm_devices();
            let (closed, changed) = input_stage::show_modal(&ctx, &mut stage, &mut o, &names, &pads, active_pad.as_ref(), &kbm);
            if changed {
                self.settings.games.insert(key, o);
                self.save_settings();
            }
            if closed {
                self.nav.focus_configure = true;
                ctx.request_repaint();
            } else {
                self.input_stage = Some(stage);
            }
        }
        self.snackbar(&ctx, content);
        if enter {
            if let Some(k) = self.lib.selected.clone() {
                self.play(&k);
            }
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.prepare_raw_input(ctx, raw);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.step_logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_frame(ui);
    }
}

/// Takes the focus for the first control of a page when asked.
fn first_focus(r: &egui::Response, flag: &mut bool) {
    if std::mem::take(flag) {
        r.request_focus();
        r.scroll_to_me(Some(egui::Align::Center));
    }
}

/// The pointer, if it's over `rect`.
fn hover_in(ui: &egui::Ui, rect: Rect) -> Option<Pos2> {
    ui.ctx().pointer_hover_pos().filter(|p| rect.contains(*p))
}

/// Why a game didn't start, from what peerparty.exe wrote: its `peerparty-why:` line in
/// the player's language, else its last line as it is (English), else None.
fn why_text(stderr: &str) -> Option<String> {
    let reason = stderr.lines().rev().find_map(|l| l.strip_prefix("peerparty-why: ")).map(|r| {
        let (key, value) = r.split_once('\t').unwrap_or((r, ""));
        (key.trim().to_string(), value.trim().to_string())
    });
    let said = match reason.as_ref().map(|(k, v)| (k.as_str(), v.clone())) {
        Some(("missing", v)) => Some(t!("why.missing", path = v)),
        Some(("not_program", v)) => Some(t!("why.not_program", path = v)),
        Some(("machine", _)) => Some(t!("why.machine").to_string()),
        Some(("elevation", _)) => Some(t!("why.elevation").to_string()),
        Some(("os", v)) => Some(t!("why.os", error = v)),
        Some(("room", _)) => Some(t!("why.room").to_string()),
        Some(("inject", _)) => Some(t!("why.inject").to_string()),
        Some(("exit", v)) => Some(t!("why.exit", code = v)),
        Some(("exit_dll", _)) => Some(t!("why.exit_dll").to_string()),
        Some(("anticheat", v)) => Some(t!("why.anticheat", file = v)),
        _ => None,
    };
    said.or_else(|| {
        let last = stderr.lines().rev().find(|l| !l.trim().is_empty() && !l.starts_with("peerparty-why: "))?;
        Some(last.trim_start_matches("peerparty: ").to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::raster::{Canvas, Textures};

    fn game(name: &str, source: Source) -> Game {
        let exe = PathBuf::from(format!(r"C:\Games\{name}\{}.exe", name.replace(' ', "")));
        Game { name: name.into(), dir: exe.parent().unwrap().to_path_buf(), exe, source, cover: None, art: None }
    }

    #[test]
    fn the_window_remembers_its_place_and_keeps_it_through_maximize_and_minimize() {
        let mut info = egui::ViewportInfo::default();
        assert_eq!(window_place(None, &info), None, "not known yet");
        info.outer_rect = Some(Rect::from_min_size(pos2(100.4, 50.0), vec2(1408.0, 900.0)));
        info.inner_rect = Some(Rect::from_min_size(pos2(108.0, 81.0), vec2(1392.0, 861.0)));
        info.maximized = Some(false);
        let placed = window_place(None, &info).unwrap();
        assert_eq!(placed, store::WindowPlace { x: 100.0, y: 50.0, w: 1392.0, h: 861.0, maximized: false });

        info.maximized = Some(true);
        info.outer_rect = Some(Rect::from_min_size(pos2(-8.0, -8.0), vec2(2768.0, 1120.0)));
        assert_eq!(window_place(Some(placed), &info), Some(store::WindowPlace { maximized: true, ..placed }), "the size to go back to stays");

        info.minimized = Some(true);
        assert_eq!(window_place(Some(placed), &info), None, "a minimized window's place says nothing");
    }

    #[test]
    fn a_reason_line_is_said_in_words_and_anything_else_is_shown_as_it_is() {
        let said = why_text("peerparty: C:\\x.exe: The system cannot find the file specified. (os error 2)\npeerparty-why: missing\tC:\\x.exe\n");
        assert_eq!(said.as_deref(), Some(t!("why.missing", path = "C:\\x.exe").as_str()));
        let said = why_text("peerparty: game exited after 0.2 s with exit code 1 (0x00000001)\npeerparty-why: exit\t0x00000001\n");
        assert_eq!(said.as_deref(), Some(t!("why.exit", code = "0x00000001").as_str()));
        // A reason this window doesn't know: the English line.
        assert_eq!(why_text("peerparty: something new\npeerparty-why: later\t\n").as_deref(), Some("something new"));
        assert_eq!(why_text("\n"), None);
    }

    /// A game whose found program changed (a tool beside it was taken for it before)
    /// keeps its options and Hide; a game added by hand owns no folder.
    #[test]
    fn options_follow_a_better_pick() {
        let found = PathBuf::from(r"C:\Games\Mallet Keep II\MK2.exe");
        let games = vec![
            Game { name: "Mallet Keep II".into(), dir: found.parent().unwrap().to_path_buf(), exe: found.clone(), source: Source::Folder, cover: None, art: None },
            scan::loose(Path::new(r"C:\Loose\Thing.exe"), Source::Added),
        ];
        let old = store::key_of(Path::new(r"C:\Games\Mallet Keep II\EDITOR.exe"));
        let loose_tool = store::key_of(Path::new(r"C:\Loose\sub\Tool.exe"));
        let mut s = Settings::default();
        s.games.insert(old.clone(), GameOptions { players: 2, exe: Some(found.clone()), ..GameOptions::default() });
        s.games.insert(loose_tool.clone(), GameOptions { players: 3, ..GameOptions::default() });
        s.hidden.push(old.clone());
        assert_eq!(owner(&games, &old), Some(store::key_of(&found)));
        assert_eq!(owner(&games, &store::key_of(&found)), None, "a game's own program is its own");
        assert_eq!(owner(&games, &loose_tool), None);
        assert!(rekey_moved(&mut s, &games));
        let o = &s.games[&store::key_of(&found)];
        assert_eq!((o.players, o.exe.clone()), (2, None), "the pick by hand is now the one found");
        assert!(!s.games.contains_key(&old));
        assert_eq!(s.games[&loose_tool].players, 3);
        assert_eq!(s.hidden, [store::key_of(&found)]);
        assert!(!rekey_moved(&mut s, &games), "once");
    }

    fn sample() -> Vec<Game> {
        [
            ("Lantern Keep", Source::Steam),
            ("Orbit Couriers", Source::Epic),
            ("Moss and Mortar", Source::Gog),
            ("Tidewatch", Source::Folder),
            ("Paper Comets", Source::Steam),
            ("Glasshouse Derby", Source::Xbox),
            ("Night Market Heist", Source::Folder),
            ("Cinder Valley", Source::Steam),
            ("Quiet Harbor", Source::Folder),
            ("Starfall Arcade", Source::Epic),
            ("Foxglove Rally", Source::Steam),
            ("Brick Signal", Source::Folder),
        ]
        .into_iter()
        .map(|(n, s)| game(n, s))
        .collect()
    }

    /// A search looks through All whatever filter is picked (Hidden searches the hidden
    /// games), and picking another filter clears it.
    #[test]
    fn a_search_looks_through_all() {
        let ctx = egui::Context::default();
        let mut app = App::with(ctx, Settings { onboarded: true, ..Settings::default() }, false);
        app.lib.scanned = sample();
        app.rebuild();
        let names = |a: &App| a.visible().into_iter().map(|i| a.lib.entries[i].name.clone()).collect::<Vec<_>>();
        let tide = store::key_of(&app.lib.entries.iter().find(|g| g.name == "Tidewatch").unwrap().exe);
        app.lib.recent = HashMap::from([(tide.clone(), 1)]);
        app.lib.category = Category::Recent;
        assert_eq!(names(&app), ["Tidewatch"]);
        app.lib.search = "lantern".into();
        assert_eq!(app.lib.shown(), Category::All);
        assert_eq!(names(&app), ["Lantern Keep"], "found outside Recent");
        app.lib.category = Category::Source(Source::Epic);
        assert_eq!(names(&app), ["Lantern Keep"], "found outside Epic");
        app.lib.pick_category(Category::All);
        assert_eq!(app.lib.search, "lantern", "All keeps the search");
        app.lib.pick_category(Category::Recent);
        assert!(app.lib.search.is_empty(), "another filter clears it");
        assert_eq!(names(&app), ["Tidewatch"]);
        // Hidden: the search stays among the hidden games.
        app.settings.hidden.push(tide);
        app.lib.pick_category(Category::Hidden);
        app.lib.search = "tide".into();
        assert_eq!(names(&app), ["Tidewatch"]);
        app.lib.search = "lantern".into();
        assert!(names(&app).is_empty());
    }

    #[test]
    fn bat_args_are_quoted_for_cmd_and_the_c_runtime() {
        assert_eq!(bat_arg("-windowed"), "-windowed");
        assert_eq!(bat_arg(""), r#""""#);
        assert_eq!(bat_arg(r"C:\Games\Rock & Stone\x.exe"), r#""C:\Games\Rock & Stone\x.exe""#);
        // A backslash before the closing quote is doubled; one not before a quote isn't.
        assert_eq!(bat_arg(r"-dir=C:\My Saves\"), r#""-dir=C:\My Saves\\""#);
        assert_eq!(bat_arg(r"C:\Saves\"), r"C:\Saves\");
        assert_eq!(bat_arg("100%"), "100%%");
        // A quote inside: escaped for the C runtime, and everything cmd would act on
        // (the quotes too) carries a caret.
        assert_eq!(bat_arg(r#"a"&x&"b"#), r#"^"a\^"^&x^&\^"b^""#);
        assert_eq!(bat_arg(r#"say \"hi\""#), r#"^"say \\\^"hi\\\^"^""#);
        // A line break would end the command; it is left out.
        assert_eq!(bat_arg("one\r\ntwo"), "onetwo");
        assert_eq!(bat_arg("a\tb"), "\"a\tb\"");
    }

    /// The test binary stands in for peerparty.exe in `a_bat_passes_its_arguments_intact`:
    /// started with PEERPARTY_TEST_ARGV naming a folder, it writes the arguments it was
    /// given there and exits, before the test harness would read them as test names.
    #[cfg(windows)]
    #[used]
    #[unsafe(link_section = ".CRT$XCU")]
    static ARGV_ECHO: extern "C" fn() = argv_echo;

    #[cfg(windows)]
    extern "C" fn argv_echo() {
        let Some(dir) = std::env::var_os("PEERPARTY_TEST_ARGV") else { return };
        let args: Vec<String> = std::env::args().skip(1).collect();
        let path = Path::new(&dir).join(format!("{}.json", std::process::id()));
        let tmp = path.with_extension("tmp");
        let _ = std::fs::write(&tmp, serde_json::to_string(&args).unwrap_or_default()).and_then(|_| std::fs::rename(&tmp, &path));
        std::process::exit(0);
    }

    /// The .bat files the launcher writes, run by cmd: every argument arrives as it was
    /// meant, in one start and in two (`start`), and nothing in a name or an argument
    /// runs as a command of its own.
    #[cfg(windows)]
    #[test]
    fn a_bat_passes_its_arguments_intact() {
        use std::os::windows::process::CommandExt;
        let dir = std::env::temp_dir().join(format!("peerparty-bat-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("ran.txt");
        let inject = format!("echo x>{}", marker.display());
        assert!(!marker.display().to_string().contains(' '), "the test folder has a space in it: {}", marker.display());
        let exe = std::env::current_exe().unwrap();
        let cases: Vec<Vec<String>> = vec![
            vec![r"C:\Games\Lantern Keep\LanternKeep.exe".into()],
            vec![r"C:\Games\Rock & Stone\x.exe".into(), "-windowed".into()],
            vec![r"C:\Games\x.exe".into(), r"-savedir=C:\My Saves\".into(), "-next".into()],
            vec![r"C:\Games\x.exe".into(), r"C:\Saves\".into(), r"\\server\share\".into()],
            vec![r"C:\Games\x.exe".into(), format!(r#"a"&{inject}&"b"#)],
            vec![r"C:\Games\x.exe".into(), format!(r#"-name="a" & {inject} & rem ""#)],
            vec![r"C:\Games\x.exe".into(), r#"say \"hi\" \\"#.into(), r#"end\""#.into(), "\"".into()],
            vec![r"C:\Games\x.exe".into(), "%USERNAME%".into(), "100%".into(), "%".into(), "".into()],
            vec![r"C:\Games\x.exe".into(), "^caret^".into(), "(paren)".into(), "<in>|out".into(), "!bang!".into(), "a,b;c=d".into()],
            vec![r"C:\Games\Nachtmarkt Größe\名前.exe".into(), "tab\there".into()],
        ];
        let bat = dir.join("start.bat");
        for (i, args) in cases.iter().enumerate() {
            for second in [None, Some(0)] {
                std::fs::write(&bat, bat_file(&format!("Rock & {inject} ^ 100%"), &bat_text(&exe.display().to_string()), args, second)).unwrap();
                // Copies made with `start` run on their own: wait for both.
                let want = if second.is_some() { 2 } else { 1 };
                // Windows now and then fails to start a process while the other tests
                // start theirs (0xC0000142, a DLL's start-up failed): that copy is
                // missing, not wrong, and the case is run again. A wrong argument or a
                // command that ran fails at once.
                for attempt in 1..=3 {
                    let out = dir.join(format!("out-{i}-{}-{attempt}", second.is_some()));
                    std::fs::create_dir_all(&out).unwrap();
                    // With no console of its own: a console made for each run costs
                    // seconds on some PCs.
                    let status = Command::new("cmd")
                        .creation_flags(0x0800_0000)
                        .args(["/d", "/c"])
                        .arg(&bat)
                        .env("PEERPARTY_TEST_ARGV", &out)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .unwrap();
                    let until = Instant::now() + Duration::from_secs(10);
                    let got = loop {
                        let got: Vec<PathBuf> = std::fs::read_dir(&out).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
                        if got.len() >= want || Instant::now() > until {
                            break got;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    };
                    for p in &got {
                        let seen: Vec<String> = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
                        assert_eq!(&seen, args, "case {i} ({second:?})");
                    }
                    assert!(!marker.exists(), "case {i} ({second:?}): an argument ran as a command");
                    if status.success() && got.len() == want {
                        break;
                    }
                    assert!(attempt < 3, "case {i} ({second:?}): cmd exited with {status}, {} of {want} copies started", got.len());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Draws the window in a few states to PNGs (in PEERPARTY_PREVIEW_DIR, when set),
    /// through the overlay's software renderer, and checks each draws something.
    /// A problem's snack stays until it's clicked; a good one goes by itself.
    #[test]
    fn a_problem_stays_until_dismissed() {
        crate::i18n::set("en");
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let mut app = App::with(ctx.clone(), Settings { onboarded: true, ..Settings::default() }, false);
        let mut frame = eframe::Frame::_new_kittest();
        let mut t = 0.0;
        let mut run = |app: &mut App, events: Vec<egui::Event>| {
            t += 0.5;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                eframe::App::logic(app, &ui.ctx().clone(), &mut frame);
                eframe::App::ui(app, ui, &mut frame);
            });
            out.textures_delta.clear();
        };
        let long_ago = Instant::now().checked_sub(Duration::from_secs(120)).unwrap();
        app.say("saved", true);
        app.snack.as_mut().unwrap().at = long_ago;
        run(&mut app, vec![]);
        assert!(app.snack.is_none(), "a good snack goes after a while");
        app.say("couldn't fix the firewall", false);
        app.snack.as_mut().unwrap().at = long_ago;
        run(&mut app, vec![]);
        run(&mut app, vec![]);
        assert!(app.snack.is_some(), "a problem stays");
        let rect: Rect = ctx.data(|d| d.get_temp(egui::Id::unique("snack-rect"))).unwrap();
        let at = rect.right_center() - vec2(20.0, 0.0);
        let click = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        run(&mut app, vec![egui::Event::PointerMoved(at), click(true)]);
        run(&mut app, vec![click(false)]);
        assert!(app.snack.is_none(), "a click dismisses it");
    }

    /// Every card in the grid answers the pointer: hovered and clicked at its middle, it's
    /// the one selected, with no game selected yet and with one (its page open) beside.
    #[test]
    fn every_card_in_the_grid_takes_a_click() {
        crate::i18n::set("en");
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let mut app = App::with(ctx.clone(), Settings { onboarded: true, ..Settings::default() }, false);
        let names = ["Lantern Keep", "Orbit Couriers", "Moss and Mortar", "Tidewatch", "Paper Comets", "Glasshouse Derby", "Night Market Heist", "Cinder Valley", "Quiet Harbor", "Starfall Arcade", "Foxglove Rally", "Copper Lagoon", "Hollow Pines", "Sundial Run", "Velvet Circuit"];
        app.lib.scanned = names.iter().map(|n| game(n, Source::Steam)).collect();
        app.lib.scanning = false;
        app.rebuild();
        let mut frame = eframe::Frame::_new_kittest();
        let mut t = 0.0;
        for size in [vec2(1280.0, 800.0), vec2(2048.0, 1100.0)] {
            for start_selected in [false, true] {
                app.lib.selected = start_selected.then(|| store::key_of(&app.lib.scanned[0].exe));
                let mut run = |app: &mut App, events: Vec<egui::Event>| {
                    t += 0.2;
                    let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), time: Some(t), events, ..Default::default() };
                    let mut out = ctx.run_ui(input, |ui| {
                        eframe::App::logic(app, &ui.ctx().clone(), &mut frame);
                        eframe::App::ui(app, ui, &mut frame);
                    });
                    out.textures_delta.clear();
                };
                for _ in 0..3 {
                    run(&mut app, vec![]);
                }
                let mut missed = Vec::new();
                for g in app.lib.scanned.clone() {
                    let key = store::key_of(&g.exe);
                    if !start_selected {
                        app.lib.selected = None;
                    }
                    // Where it is now: a card not drawn this frame keeps an old place.
                    let id = egui::Id::unique(("card-rect", key.as_str()));
                    ctx.data_mut(|d| d.remove::<Rect>(id));
                    run(&mut app, vec![]);
                    let Some(rect) = ctx.data(|d| d.get_temp::<Rect>(id)) else { continue };
                    if rect.bottom() > size.y - 60.0 {
                        continue;
                    }
                    let at = rect.center();
                    let click = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
                    run(&mut app, vec![egui::Event::PointerMoved(at)]);
                    let over = format!("{:?}", ctx.layer_id_at(at));
                    run(&mut app, vec![click(true)]);
                    run(&mut app, vec![click(false)]);
                    run(&mut app, vec![egui::Event::PointerMoved(pos2(1.0, size.y - 1.0))]);
                    if app.lib.selected.as_deref() != Some(key.as_str()) {
                        missed.push(format!("{} at {:?}: {over}", g.name, rect));
                    }
                }
                assert!(missed.is_empty(), "{size:?}, selected first {start_selected}: no answer from {missed:#?}");
            }
        }
    }

    /// Play's plan: with a copy running, exactly one copy more, with --multi-instance;
    /// with nothing running and two players, the second copy later. The command a .bat
    /// or the game's page shows has no --copy-saves.
    #[test]
    fn play_starts_one_copy_more() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let one = s(&[r"C:\g\a.exe"]);
        let two = s(&["--multi-instance", r"C:\g\a.exe"]);
        assert_eq!(plan(one.clone(), 1, false, false, false), Plan { now: one.clone(), later: None });
        assert_eq!(plan(two.clone(), 2, false, false, false), Plan { now: two.clone(), later: Some(two.clone()) });
        for (cmd, players) in [(one.clone(), 1), (two.clone(), 2)] {
            assert_eq!(plan(cmd, players, false, true, false), Plan { now: two.clone(), later: None }, "{players}");
        }
        assert_eq!(plan(one.clone(), 1, false, true, true), Plan { now: one, later: None }, "an Xbox app game: one copy");
        // Split screen: one peerparty.exe runs all copies. Adding another copy while
        // running strips the split flags and launches one --multi-instance copy.
        let split = s(&["--split-screen", "--instances", "3", "--layout", "top2", "--no-kbm", "--no-sync", "--render-scale", "75", "--no-upscale", "--fps", "60", "--no-vram-budget", "--no-cpu-balance", "--monitor", "2", r"C:\g\a.exe"]);
        assert_eq!(plan(split.clone(), 3, true, false, false), Plan { now: split.clone(), later: None });
        assert_eq!(plan(split, 3, true, true, false), Plan { now: two, later: None });
        let ctx = egui::Context::default();
        let mut app = App::with(ctx, Settings { onboarded: true, ..Settings::default() }, false);
        app.lib.scanned = sample();
        app.rebuild();
        let g = app.lib.entries[0].clone();
        let o = GameOptions { players: 2, ..GameOptions::default() };
        assert!(!app.command(&g, &o).iter().any(|a| a == "--copy-saves"));
        let o_split = GameOptions { players: 4, split_screen: true, split_layout: "vertical".into(), ..GameOptions::default() };
        let mut o_inputs = o_split.clone();
        o_inputs.set_split_input(1, "kbm");
        assert_eq!(o_inputs.split_inputs_arg().as_deref(), Some("auto,kbm,auto,auto"));
        assert_eq!(o_split.split_inputs_arg(), None, "all auto: no --inputs");
        o_inputs.players = 2;
        o_inputs.set_split_input(3, "pad");
        assert_eq!(o_inputs.split_inputs_arg().as_deref(), Some("auto,kbm"), "only the players there are");
        let cmd = app.command(&g, &o_split);
        assert_eq!(&cmd[..5], ["--split-screen", "--instances", "4", "--layout", "vertical"]);
        assert!(!cmd.iter().any(|a| a == "--copy-saves"));
        // 3 players default to the 2+1 layout; --no-kbm is emitted only when no player
        // explicitly chose Keyboard and mouse.
        let o3 = GameOptions { players: 3, split_screen: true, split_no_kbm: true, ..GameOptions::default() };
        let cmd3 = app.command(&g, &o3);
        assert_eq!(&cmd3[..6], ["--split-screen", "--instances", "3", "--layout", "top2", "--no-kbm"]);
        let mut o3_kbm = o3.clone();
        o3_kbm.set_split_input(0, "kbm");
        assert!(!app.command(&g, &o3_kbm).iter().any(|a| a == "--no-kbm"));
    }

    /// Play with copy 2 waiting starts it now; Cancel drops it; and when the game's last
    /// copy closes first, it isn't started on its own.
    #[test]
    fn a_waiting_copy_can_go_now_or_not() {
        crate::i18n::set("en");
        let ctx = egui::Context::default();
        let mut settings = Settings { onboarded: true, after_launch: "keep".into(), ..Settings::default() };
        let mut app = App::with(ctx.clone(), settings.clone(), false);
        app.lib.scanned = sample();
        app.rebuild();
        // Something harmless in peerparty.exe's place: it exits at once.
        app.sessions.peerparty = PathBuf::from(r"C:\Windows\System32\where.exe");
        let key = store::key_of(&app.lib.entries[0].exe);
        settings.games.insert(key.clone(), GameOptions { players: 2, ..GameOptions::default() });
        app.settings.games = settings.games.clone();
        app.play(&key);
        assert_eq!(app.sessions.sessions.len(), 1);
        assert_eq!(app.sessions.pending.len(), 1);
        assert!(!app.sessions.pending[0].args.iter().any(|a| a == "--copy-saves"));
        // Too soon after the first: turned away. Then Play starts the waiting copy now.
        app.play(&key);
        assert_eq!((app.sessions.sessions.len(), app.sessions.pending.len()), (1, 1));
        let long_ago = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        app.sessions.sessions[0].started = long_ago;
        app.play(&key);
        assert_eq!((app.sessions.sessions.len(), app.sessions.pending.len()), (2, 0));
        assert_eq!(app.sessions.sessions[1].player, 2);
        // Copies running with nothing pending: Play does not start another instance.
        app.sessions.sessions[1].started = long_ago;
        app.play(&key);
        assert_eq!((app.sessions.sessions.len(), app.sessions.pending.len()), (2, 0));
        // Cancel drops a waiting copy.
        app.sessions.pending.push(PendingStart { at: Instant::now() + Duration::from_secs(30), key: key.clone(), name: "x".into(), args: vec![], player: 4 });
        app.cancel_pending(&key);
        assert!(app.sessions.pending.is_empty());
        // The game's copies all close before copy 2's turn: it isn't started after.
        app.sessions.pending.push(PendingStart { at: Instant::now() + Duration::from_secs(30), key: key.clone(), name: "x".into(), args: vec![], player: 4 });
        for s in &app.sessions.sessions {
            app.sessions.ended_tx.send((s.id, Some(0))).unwrap();
        }
        app.tick();
        assert!(app.sessions.sessions.is_empty());
        assert!(app.sessions.pending.is_empty(), "nothing starts on its own after everything closed");
    }

    /// A split-screen session counts all its players as running.
    #[test]
    fn a_sessions_players_are_all_running() {
        let ctx = egui::Context::default();
        let mut app = App::with(ctx, Settings { onboarded: true, ..Settings::default() }, false);
        let at = Instant::now();
        app.sessions.sessions.push(Session { id: 3, key: "k".into(), name: "x".into(), player: 1, split_players: 3, started: at, stderr: Arc::default(), pid: 0 });
        assert_eq!(app.sessions.running("k"), vec![1, 2, 3]);
    }

    #[test]
    fn window_renders() {
        let dir = std::env::var_os("PEERPARTY_PREVIEW_DIR");
        crate::i18n::set(&std::env::var("PEERPARTY_LANG").unwrap_or_else(|_| "en".into()));
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx);
        let mut settings = Settings { onboarded: true, ..Settings::default() };
        settings.prefs.room = peerparty_core::inet::RoomCode::generate().to_string();
        let mut app = App::with(ctx.clone(), settings, false);
        app.checks.firewall = crate::firewall::Checker::letting_everything_in();
        app.lib.scanned = sample();
        app.rebuild();
        app.lib.category = Category::All;
        let (w, h) = std::env::var("PEERPARTY_PREVIEW_SIZE")
            .ok()
            .and_then(|s| s.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
            .unwrap_or((1440usize, 900usize));
        let mut tex = Textures::default();
        let mut frame = eframe::Frame::_new_kittest();
        let mut t = 0.0;
        let scenes: [(&str, &dyn Fn(&mut App)); 16] = [
            ("library", &|a: &mut App| a.lib.selected = None),
            ("game", &|a: &mut App| a.lib.selected = Some(store::key_of(&a.lib.entries[3].exe))),
            ("together", &|a: &mut App| a.open_view(View::Together, false)),
            ("settings", &|a: &mut App| a.open_view(View::Settings, false)),
            ("settings-overlay", &|a: &mut App| a.settings_tab = settings::Tab::Overlay),
            ("welcome", &|a: &mut App| {
                a.view = View::Library;
                a.welcome = Some(welcome::Welcome::new(&a.settings.prefs));
            }),
            ("welcome-who", &|a: &mut App| {
                let w = a.welcome.as_mut().unwrap();
                w.step = 1;
                w.preview_choices(true, true, false);
            }),
            ("welcome-done", &|a: &mut App| a.welcome.as_mut().unwrap().step = 2),
            ("list", &|a: &mut App| {
                a.welcome = None;
                a.settings.list_view = true;
                a.nav.pad_mode = true;
            }),
            ("game-two", &|a: &mut App| {
                a.settings.list_view = false;
                a.nav.pad_mode = false;
                let key = store::key_of(&a.lib.entries[3].exe);
                a.settings.games.insert(key.clone(), GameOptions { players: 2, ..GameOptions::default() });
                a.lib.selected = Some(key);
            }),
            ("game-saves", &|a: &mut App| {
                // A game that isn't an Xbox app's, two players: its Saves card.
                let key = store::key_of(&a.lib.entries[0].exe);
                a.settings.games.insert(key.clone(), GameOptions { players: 2, split_screen: true, seed_saves: true, ..GameOptions::default() });
                a.lib.selected = Some(key);
            }),
            ("game-split", &|a: &mut App| {
                // Three players (their layouts don't fit a row) in a game that isn't an
                // Xbox app's.
                let key = store::key_of(&a.lib.entries[1].exe);
                a.settings.games.insert(key.clone(), GameOptions { players: 3, split_screen: true, split_layout: "top2".into(), ..GameOptions::default() });
                a.lib.selected = Some(key);
            }),
            ("game-official", &|a: &mut App| {
                // Official Servers picked: the network switch on its second option, and
                // where online play goes in place of who can join.
                let key = store::key_of(&a.lib.entries[3].exe);
                a.settings.games.insert(key.clone(), GameOptions { official_servers: true, ..GameOptions::default() });
                a.lib.selected = Some(key);
            }),
            ("game-waiting", &|a: &mut App| {
                let key = store::key_of(&a.lib.entries[3].exe);
                a.settings.games.remove(&key);
                let name = a.lib.entries[3].name.clone();
                a.sessions.sessions.push(Session { id: 9_999, key: key.clone(), name: name.clone(), player: 1, split_players: 0, started: Instant::now(), stderr: Arc::default(), pid: 0 });
                a.sessions.pending.push(PendingStart { at: Instant::now() + Duration::from_secs(9), key, name, args: vec![], player: 2 });
            }),
            ("game-another", &|a: &mut App| {
                a.sessions.pending.clear();
                let key = store::key_of(&a.lib.entries[3].exe);
                a.settings.games.insert(key, GameOptions { players: 1, ..GameOptions::default() });
            }),
            ("settings-update", &|a: &mut App| {
                a.sessions.sessions.clear();
                a.lib.selected = None;
                a.open_view(View::Settings, false);
                a.settings_tab = settings::Tab::About;
                crate::update::preview();
            }),
        ];
        for (name, set) in scenes {
            set(&mut app);
            let mut canvas = Canvas::new(w, h);
            for i in 0..4 {
                t += 0.4;
                let mut events = Vec::new();
                if name == "library" || name == "game" {
                    // The pointer over the second card, for its light.
                    events.push(egui::Event::PointerMoved(pos2(520.0, 230.0)));
                }
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(w as f32, h as f32))),
                    time: Some(t),
                    focused: i == 0,
                    events,
                    ..Default::default()
                };
                let out = ctx.run_ui(input, |ui| {
                    eframe::App::logic(&mut app, &ui.ctx().clone(), &mut frame);
                    eframe::App::ui(&mut app, ui, &mut frame);
                });
                tex.apply(out.textures_delta);
                // The frames before the last settle layout and animations; only the last
                // is looked at, so only it is drawn (drawing all four took most of the
                // test's time, unoptimized).
                if i < 3 {
                    continue;
                }
                let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
                canvas.clear(theme::BG);
                tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
            }
            let lit = canvas.px.iter().filter(|p| (**p & 0xff_ffff) != 0).count();
            assert!(lit > 100_000, "{name} drew {lit} pixels");
            if let Some(d) = &dir {
                let rgba: Vec<u8> = canvas.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect();
                image::RgbaImage::from_raw(w as u32, h as u32, rgba).unwrap().save(std::path::Path::new(d).join(format!("window-{name}.png"))).unwrap();
            }
        }
    }

    /// An abstract cover for a made-up game, drawn in code: a sky, a sun, stars at night
    /// and layered hills, `seed` picking the colours and shapes.
    fn cover_art(seed: u32) -> image::RgbaImage {
        let (w, h) = (600u32, 900u32);
        let palettes: [([u8; 3], [u8; 3], [u8; 3], bool); 6] = [
            ([20, 24, 60], [240, 140, 80], [60, 30, 70], false),
            ([8, 10, 30], [40, 50, 110], [20, 24, 50], true),
            ([120, 190, 230], [250, 230, 200], [70, 130, 80], false),
            ([60, 20, 80], [240, 90, 130], [40, 15, 50], true),
            ([30, 70, 90], [200, 240, 230], [20, 60, 70], false),
            ([90, 40, 20], [250, 200, 120], [70, 35, 25], false),
        ];
        let (top, horizon, ground, stars) = palettes[(seed % 6) as usize];
        let mix = |a: [u8; 3], b: [u8; 3], t: f32| -> [u8; 3] { [0, 1, 2].map(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t.clamp(0.0, 1.0)) as u8) };
        let sun = (150.0 + (seed * 97 % 300) as f32, 230.0 + (seed * 53 % 200) as f32, 50.0 + (seed * 31 % 50) as f32);
        let mut img = image::RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32, y as f32 / h as f32);
                let mut c = mix(top, horizon, fy / 0.65);
                let d = ((fx - sun.0).powi(2) + (y as f32 - sun.1).powi(2)).sqrt();
                c = if d < sun.2 { mix(c, [255, 245, 220], 0.9) } else { mix(c, horizon, (1.0 - (d - sun.2) / 220.0).max(0.0) * 0.5) };
                if stars && fy < 0.5 && (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663) ^ seed.wrapping_mul(83_492_791)) % 1000 < 2 {
                    c = [230, 230, 255];
                }
                for layer in 0..3 {
                    let l = layer as f32;
                    let (base, amp, freq, phase) = (0.55 + l * 0.12, 0.06 - l * 0.012, 0.008 + l * 0.005 + (seed % 5) as f32 * 0.001, seed as f32 * 1.7 + l);
                    let hill = (base + amp * (fx * freq + phase).sin() + amp * 0.5 * (fx * freq * 2.3 + phase * 0.7).sin()) * h as f32;
                    if y as f32 > hill {
                        c = mix(ground, [5, 5, 10], l * 0.3 + (fy - 0.55).max(0.0));
                    }
                }
                img.put_pixel(x, y, image::Rgba([c[0], c[1], c[2], 255]));
            }
        }
        img
    }

    /// A screenshot of the launcher for docs and reviews (launcher.png): made-up games with
    /// covers drawn in code, a made-up player, one game selected. Run by hand:
    /// `PEERPARTY_PREVIEW_DIR=<dir> cargo test -p peerparty readme_ -- --ignored`.
    #[test]
    #[ignore = "makes the README's screenshots; run by hand with PEERPARTY_PREVIEW_DIR"]
    fn readme_launcher_screenshot() {
        let Some(dir) = std::env::var_os("PEERPARTY_PREVIEW_DIR") else { return };
        crate::i18n::set("en");
        let ctx = egui::Context::default();
        covers::install(&ctx);
        theme::install_fonts(&ctx);
        theme::apply(&ctx);
        let covers = std::env::temp_dir().join("peerparty-readme-covers");
        std::fs::create_dir_all(&covers).unwrap();
        let mut games = sample();
        for (i, g) in games.iter_mut().enumerate() {
            let p = covers.join(format!("{i}.png"));
            cover_art(i as u32).save(&p).unwrap();
            g.cover = Some(p);
        }
        let mut settings = Settings { onboarded: true, ..Settings::default() };
        settings.prefs.name = "Robin".into();
        settings.prefs.room = peerparty_core::inet::RoomCode::generate().to_string();
        settings.prefs.public = true;
        let mut app = App::with(ctx.clone(), settings, false);
        app.checks.firewall = crate::firewall::Checker::letting_everything_in();
        app.lib.scanned = games;
        app.rebuild();
        app.lib.category = Category::All;
        app.lib.selected = app.lib.entries.iter().find(|g| g.name == "Cinder Valley").map(|g| store::key_of(&g.exe));
        let (w, h) = (1440usize, 900usize);
        let (mut tex, mut frame) = (Textures::default(), eframe::Frame::_new_kittest());
        let mut canvas = Canvas::new(w, h);
        // The covers load on a thread of their own: frames until they're in.
        for i in 0..60 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(w as f32, h as f32))),
                time: Some(f64::from(i) * 0.4),
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                eframe::App::logic(&mut app, &ui.ctx().clone(), &mut frame);
                eframe::App::ui(&mut app, ui, &mut frame);
            });
            tex.apply(out.textures_delta);
            if i == 59 {
                let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
                canvas.clear(theme::BG);
                tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
            } else {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        let rgb: Vec<u8> = canvas.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        image::RgbImage::from_raw(w as u32, h as u32, rgb).unwrap().save(std::path::Path::new(&dir).join("launcher.png")).unwrap();
    }
}
