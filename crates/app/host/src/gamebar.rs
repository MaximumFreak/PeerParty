//! Whether the Xbox Game Bar overlay is open over the game, so the overlay leaves the
//! controller, keyboard and mouse to it meanwhile.
//!
//! Game Bar's open overlay is a full-screen CoreWindow owned by GameBar.exe that never
//! becomes the foreground window (the game stays in front, so the host's foreground
//! check doesn't notice it) and that `EnumWindows` doesn't list. So the game's area is
//! hit-tested instead: open when at least 4 of 5 points land on a Game Bar window (a
//! pinned widget is small). The same probe as DSZ's (virt/gamebar.rs), checked there
//! against Game Bar 7.326.
//!
//! Other overlays that take the foreground (Task View, Alt+Tab, the Start menu) already
//! close PeerParty's: the game is no longer in front.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, WindowFromPoint};

/// Look this often (each look is five WindowFromPoint calls).
const EVERY: Duration = Duration::from_millis(100);
/// Forget which processes are Game Bar this often (process ids get reused).
const NAMES_FOR: Duration = Duration::from_secs(30);

/// Throttled hit-test probe detecting whether Xbox Game Bar covers a game pane.
pub struct GameBar {
    open: bool,
    checked: Option<Instant>,
    names: HashMap<u32, bool>,
    names_at: Instant,
}

impl Default for GameBar {
    fn default() -> Self {
        Self::new()
    }
}

impl GameBar {
    /// Creates a new Game Bar visibility probe with an empty process cache.
    pub fn new() -> GameBar {
        GameBar {
            open: false,
            checked: None,
            names: HashMap::new(),
            names_at: Instant::now(),
        }
    }

    /// Whether Game Bar covers `area` (the game's client area on screen), looked at
    /// most every EVERY.
    pub fn open(&mut self, area: Option<peerparty_display::desktop::Rect>) -> bool {
        self.open_any(area.as_slice())
    }

    /// Whether Game Bar covers any rect in `areas`, evaluated together inside a single
    /// throttled probe window so secondary monitors are not skipped by Monitor 0's cache.
    pub fn open_any(&mut self, areas: &[peerparty_display::desktop::Rect]) -> bool {
        self.open_any_with(areas, Instant::now(), covered)
    }

    fn open_any_with(
        &mut self,
        areas: &[peerparty_display::desktop::Rect],
        now: Instant,
        mut probe: impl FnMut(RECT, &mut HashMap<u32, bool>) -> bool,
    ) -> bool {
        if self.checked.is_some_and(|t| now.duration_since(t) < EVERY) {
            return self.open;
        }
        self.checked = Some(now);
        if now.duration_since(self.names_at) >= NAMES_FOR {
            self.names.clear();
            self.names_at = now;
        }
        self.open = areas
            .iter()
            .filter(|r| r.right > r.left && r.bottom > r.top)
            .any(|r| {
                probe(
                    RECT {
                        left: r.left,
                        top: r.top,
                        right: r.right,
                        bottom: r.bottom,
                    },
                    &mut self.names,
                )
            });
        self.open
    }
}

/// The five points looked at in `r`: the middle and the middle of each quarter.
fn points(r: RECT) -> [(i32, i32); 5] {
    let (left, top) = (i64::from(r.left), i64::from(r.top));
    let (w, h) = (i64::from(r.right) - left, i64::from(r.bottom) - top);
    let at = |fx: i64, fy: i64| ((left + w * fx / 4) as i32, (top + h * fy / 4) as i32);
    [at(2, 2), at(1, 1), at(3, 1), at(1, 3), at(3, 3)]
}

/// At least 4 of the 5 points land on Game Bar. `names` caches process id -> Game Bar.
fn covered(r: RECT, names: &mut HashMap<u32, bool>) -> bool {
    if r.right <= r.left || r.bottom <= r.top {
        return false;
    }
    let mut hits = 0;
    for (i, (x, y)) in points(r).into_iter().enumerate() {
        let mut pid = 0u32;
        // SAFETY: `POINT` is a plain value struct; `hwnd` is checked non-null before
        // passing it to `GetWindowThreadProcessId` with a valid local `&mut pid`.
        unsafe {
            let hwnd = WindowFromPoint(POINT { x, y });
            if !hwnd.is_null() {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
        }
        if pid != 0
            && *names
                .entry(pid)
                .or_insert_with(|| image_name(pid).is_some_and(|n| is_gamebar_exe(&n)))
        {
            hits += 1;
        }
        // Two misses: it can't reach 4.
        if i + 1 - hits >= 2 {
            return false;
        }
    }
    hits >= 4
}

fn is_gamebar_exe(name: &str) -> bool {
    name.eq_ignore_ascii_case("gamebar.exe")
        || name.eq_ignore_ascii_case("xboxgamebarwidgets.exe")
        || name.eq_ignore_ascii_case("gamebarftserver.exe")
}

/// A process's exe file name.
fn image_name(pid: u32) -> Option<String> {
    let path = peerparty_rt::os::process_exe(pid)?;
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamebar_processes() {
        assert!(is_gamebar_exe("GameBar.exe"));
        assert!(is_gamebar_exe("XboxGameBarWidgets.exe"));
        assert!(is_gamebar_exe("GameBarFTServer.exe"));
        assert!(!is_gamebar_exe("explorer.exe"));
    }

    #[test]
    fn points_fall_inside_the_game() {
        let r = RECT {
            left: 100,
            top: 50,
            right: 1100,
            bottom: 850,
        };
        let p = points(r);
        assert_eq!(p[0], (600, 450));
        for (x, y) in p {
            assert!(x > r.left && x < r.right && y > r.top && y < r.bottom);
        }
    }

    #[test]
    fn open_any_probes_secondary_monitors_in_same_throttle_window() {
        let mut gb = GameBar::new();
        let mon0 = peerparty_display::desktop::Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let mon1 = peerparty_display::desktop::Rect {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let t0 = Instant::now();
        let mut probed = Vec::new();
        let open = gb.open_any_with(&[mon0, mon1], t0, |r, _| {
            probed.push(r.left);
            r.left == 1920
        });
        assert!(open, "Game Bar on monitor 1 must be detected");
        assert_eq!(probed, vec![0, 1920]);

        // Within the throttle window, cached state is reused without probing.
        probed.clear();
        let cached = gb.open_any_with(&[mon0, mon1], t0 + Duration::from_millis(50), |r, _| {
            probed.push(r.left);
            false
        });
        assert!(cached);
        assert!(probed.is_empty());

        // After the throttle window elapses, both monitors are probed again.
        let closed = gb.open_any_with(&[mon0, mon1], t0 + EVERY, |r, _| {
            probed.push(r.left);
            false
        });
        assert!(!closed);
        assert_eq!(probed, vec![0, 1920]);
    }

    #[test]
    fn open_any_skips_degenerate_rects() {
        let mut gb = GameBar::new();
        let empty = peerparty_display::desktop::Rect {
            left: 100,
            top: 100,
            right: 100,
            bottom: 200,
        };
        let inverted = peerparty_display::desktop::Rect {
            left: 500,
            top: 400,
            right: 100,
            bottom: 200,
        };
        let mut probed = false;
        let open = gb.open_any_with(&[empty, inverted], Instant::now(), |_, _| {
            probed = true;
            true
        });
        assert!(!open);
        assert!(!probed, "empty or inverted rects must not be hit-tested");
    }
}
