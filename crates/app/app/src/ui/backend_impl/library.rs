//! Game library discovery, compatibility inspection, icon/thumbnail loading,
//! and Steam ID lookup helpers for [`super::AppBackendImpl`].

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use peerparty_shell_ui::backend::{
    CompatInfo, GameEntry, GameSource, RgbaImageData, ScanEvent, SteamIdLook,
};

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

pub(super) fn scan_library(
    folders: &[PathBuf],
    wake: Box<dyn Fn() + Send + Sync>,
) -> Receiver<ScanEvent> {
    let (tx, rx) = channel();
    let folders = folders.to_vec();
    std::thread::spawn(move || {
        const WAKE_INTERVAL_MS: u64 = 100;
        let scan_start = std::time::Instant::now();
        let last_wake_ms = std::sync::atomic::AtomicU64::new(u64::MAX);
        peerparty_scan::scan::scan_with(folders, |f| {
            let is_done = matches!(f, peerparty_scan::scan::Found::Done);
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
            if tx.send(ev).is_ok() {
                if is_done {
                    wake();
                } else {
                    let now_ms =
                        u64::try_from(scan_start.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
                    let prev = last_wake_ms.load(std::sync::atomic::Ordering::Relaxed);
                    if (prev == u64::MAX || now_ms.saturating_sub(prev) >= WAKE_INTERVAL_MS)
                        && last_wake_ms
                            .compare_exchange(
                                prev,
                                now_ms,
                                std::sync::atomic::Ordering::Relaxed,
                                std::sync::atomic::Ordering::Relaxed,
                            )
                            .is_ok()
                    {
                        wake();
                    }
                }
            }
        });
    });
    rx
}

pub(super) fn inspect_compat(exe: &Path, dir: &Path) -> CompatInfo {
    peerparty_scan::compat::inspect(exe, dir)
}

pub(super) fn find_game_root(exe: &Path, folders: &[PathBuf]) -> Option<(PathBuf, bool)> {
    peerparty_sys::gameroot::find(exe, folders).map(|(p, _)| (p, true))
}

pub(super) fn list_programs(dir: &Path) -> Vec<PathBuf> {
    peerparty_scan::mainexe::programs(dir)
}

pub(super) fn root_programs(root: &Path) -> Vec<PathBuf> {
    peerparty_scan::mainexe::root_programs(root)
}

pub(super) fn steam_id_check(exe: &Path, dir: &Path) -> (SteamIdLook, bool) {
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

pub(super) fn steam_id_missing(look: &SteamIdLook, exe: &Path) -> bool {
    if !look.uses_steam {
        return false;
    }
    peerparty_scan::steamid::Game {
        uses_steam: look.uses_steam,
        programs: look.programs.clone(),
    }
    .missing(exe)
}

pub(super) fn load_image_thumbnail(path: &Path, size: u32) -> Option<RgbaImageData> {
    crate::ui::covers::load_bounded_thumbnail(path, size)
        .ok()
        .map(|img| RgbaImageData {
            w: img.width(),
            h: img.height(),
            rgba: img.into_raw(),
        })
}

pub(super) fn load_icon_rgba(exe: &Path, png: Option<&Path>, size: usize) -> Option<RgbaImageData> {
    if let Some(img) = png.and_then(|p| load_image_thumbnail(p, size as u32)) {
        return Some(img);
    }
    crate::platform::exe_icon(exe, i32::try_from(size).unwrap_or(64)).and_then(|r| {
        let (Ok(w), Ok(h)) = (u32::try_from(r.width), u32::try_from(r.height)) else {
            return None;
        };
        if w == 0 || h == 0 {
            return None;
        }
        Some(RgbaImageData {
            rgba: r.pixels,
            w,
            h,
        })
    })
}

pub(super) fn loose_game(exe: &Path, source: GameSource) -> GameEntry {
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
